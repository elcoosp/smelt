//! M6 bounds-harness acceptance tests.
//!
//! These pin the plan's §4.2 M6 launch gate and §4.1 budget table, quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! §4.2 (M6 gate):
//! > "every bound measured within 10% (blaze rule); no-op ≤0.5 ms; warm edit
//! >  ≤2 ms on the target corpus"
//!
//! §4.1 (the budgeted rows):
//! > "| No-op rebuild | ... | **~0.2 ms** _(derived)_ |"
//! > "| Warm 1-line edit | ... | **~1.75 ms typical** _(derived)_; ~3.9 ms
//! >  pessimistic |"
//! > "| Image hot-patch | ... | **~1 µs** _(derived)_ |"
//! > "| 10,000-fn link | ... | **~1.2 ms serial / ~0.1 ms parallel**
//! >  _(derived)_ |"
//! > "| 50-crate cascade | ... | **~5–8 ms** _(derived)_ |"
//! > "| Warm-edit critical path | ... | **~50 µs** _(derived)_ |"
//!
//! [`drive_bounds`](smelt_cas::drive_bounds) is the harness that makes that
//! gate mechanically checkable: every §4.1 µs-bound metric must carry a
//! measurement ("every bound measured"), each measurement must sit within
//! 10% of the plan's bound (the blaze rule), and the two §4.2 hard gates
//! (no-op ≤ 500 µs, warm edit ≤ 2000 µs) hold regardless. The planted
//! control proves the check has teeth.

use smelt_cas::{
    BLAZE_TOLERANCE_PCT, BoundsViolation, Measurement, Metric, bounds_fixture, drive_bounds,
    planted_over_budget,
};

/// Every metric measured exactly at its §4.1 bound.
fn at_budget() -> Vec<Measurement> {
    Metric::ALL
        .iter()
        .map(|&metric| Measurement {
            metric,
            measured_us: metric.budget_us(),
        })
        .collect()
}

#[test]
fn budgets_match_the_plan_table() {
    // §4.1 bound, µs. §4.2 names hard gates for exactly two rows.
    let cases = [
        (Metric::NoOpRebuild, 200, Some(500)),
        (Metric::WarmEdit, 1750, Some(2000)),
        (Metric::HotPatch, 1, None),
        (Metric::Link10kFns, 1200, None),
        (Metric::Cascade50, 8000, None),
        (Metric::WarmEditPath, 50, None),
    ];
    for (metric, budget, gate) in cases {
        assert_eq!(metric.budget_us(), budget, "{metric:?} §4.1 bound");
        assert_eq!(metric.hard_gate_us(), gate, "{metric:?} §4.2 gate");
    }
    assert_eq!(BLAZE_TOLERANCE_PCT, 10, "§4.2: within 10% (blaze rule)");
    assert_eq!(Metric::ALL.len(), 6, "six µs-bound rows in §4.1");
}

#[test]
fn every_bound_measured_within_ten_percent_passes() {
    // §4.2: "every bound measured within 10% (blaze rule)". At-budget
    // measurements must pass with zero violations.
    let report = drive_bounds(&at_budget());
    assert!(
        report.violations.is_empty(),
        "at-budget runs are inside the blaze rule: {:?}",
        report.violations
    );
    assert_eq!(report.within_budget.len(), 6);
}

#[test]
fn exactly_ten_percent_over_the_bound_passes() {
    // "within 10%" is inclusive: a measurement at bound + 10% still passes.
    let mut measurements = at_budget();
    for measurement in &mut measurements {
        let budget = measurement.metric.budget_us();
        measurement.measured_us = budget + budget * BLAZE_TOLERANCE_PCT / 100;
    }
    let report = drive_bounds(&measurements);
    assert!(
        report.violations.is_empty(),
        "bound + 10% is still within the blaze rule: {:?}",
        report.violations
    );
}

#[test]
fn more_than_ten_percent_over_the_bound_is_caught() {
    // One microsecond past each row's blaze-rule limit must be flagged —
    // unambiguously over, whatever the row's budget.
    let mut measurements = at_budget();
    for measurement in &mut measurements {
        measurement.measured_us = measurement.metric.limit_us() + 1;
    }
    let report = drive_bounds(&measurements);
    assert_eq!(
        report.violations.len(),
        6,
        "every metric past the tolerance is over budget: {:?}",
        report.violations
    );
    for violation in &report.violations {
        assert!(
            matches!(violation, BoundsViolation::OverBudget { .. }),
            "expected OverBudget, got {violation:?}"
        );
    }
}

#[test]
fn the_launch_gates_hard_limits_are_enforced() {
    // §4.2: "no-op ≤0.5 ms; warm edit ≤2 ms". A warm edit 43% over its
    // budget trips the hard gate (and the blaze rule); the others pass.
    let mut measurements = at_budget();
    for measurement in &mut measurements {
        if measurement.metric == Metric::WarmEdit {
            measurement.measured_us = 2500;
        }
    }
    let report = drive_bounds(&measurements);
    assert!(
        report.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::HardGate {
                metric: Metric::WarmEdit,
                gate_us: 2000,
                ..
            }
        )),
        "the 2 ms warm-edit gate must fire: {:?}",
        report.violations
    );
    // A no-op rebuild past the 0.5 ms gate fires too.
    let mut measurements = at_budget();
    for measurement in &mut measurements {
        if measurement.metric == Metric::NoOpRebuild {
            measurement.measured_us = 600;
        }
    }
    let report = drive_bounds(&measurements);
    assert!(
        report.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::HardGate {
                metric: Metric::NoOpRebuild,
                gate_us: 500,
                ..
            }
        )),
        "the 0.5 ms no-op gate must fire: {:?}",
        report.violations
    );
}

#[test]
fn an_unmeasured_bound_is_flagged() {
    // §4.2: "every bound measured" — a missing measurement is a violation,
    // not a silent pass.
    let measurements: Vec<Measurement> = at_budget()
        .into_iter()
        .filter(|m| m.metric != Metric::HotPatch)
        .collect();
    let report = drive_bounds(&measurements);
    assert!(
        report
            .violations
            .contains(&BoundsViolation::Unmeasured(Metric::HotPatch)),
        "the unmeasured hot-patch bound must be flagged: {:?}",
        report.violations
    );
}

#[test]
fn faster_than_budget_is_never_a_violation() {
    // The blaze rule bounds regressions only: a faster run passes.
    let measurements: Vec<Measurement> = Metric::ALL
        .iter()
        .map(|&metric| Measurement {
            metric,
            measured_us: metric.budget_us() / 2,
        })
        .collect();
    let report = drive_bounds(&measurements);
    assert!(report.violations.is_empty(), "{:?}", report.violations);
}

#[test]
fn planted_over_budget_is_caught_and_the_honest_fixture_is_clean() {
    // The planted control: the warm-edit row measured 25% over its §4.1
    // bound. A correct harness catches OverBudget — and the §4.2 2 ms hard
    // gate, because 1750 µs + 25% exceeds it.
    let planted = planted_over_budget();
    assert!(
        planted.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::OverBudget {
                metric: Metric::WarmEdit,
                ..
            }
        )),
        "the planted warm-edit overrun must be caught: {:?}",
        planted.violations
    );
    assert!(
        planted.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::HardGate {
                metric: Metric::WarmEdit,
                ..
            }
        )),
        "25% over 1.75 ms crosses the 2 ms gate: {:?}",
        planted.violations
    );
    let honest = bounds_fixture();
    assert!(
        honest.violations.is_empty(),
        "the honest fixture is at-budget: {:?}",
        honest.violations
    );
}

#[test]
fn duplicate_measurements_resolve_to_the_last_one() {
    // A metric measured twice keeps its latest reading — the harness never
    // cherry-picks the faster sample.
    let mut measurements = at_budget();
    measurements.retain(|m| m.metric != Metric::WarmEditPath);
    measurements.push(Measurement {
        metric: Metric::WarmEditPath,
        measured_us: 30,
    });
    measurements.push(Measurement {
        metric: Metric::WarmEditPath,
        measured_us: 500,
    });
    let report = drive_bounds(&measurements);
    assert!(
        report.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::OverBudget {
                metric: Metric::WarmEditPath,
                ..
            }
        )),
        "the last reading (500 µs) must be the one checked: {:?}",
        report.violations
    );
}
