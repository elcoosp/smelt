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
    BLAZE_TOLERANCE_PCT, BoundsViolation, LaunchGateVerdict, Measurement, Metric, RunnerClass,
    bounds_fixture, drive_bounds, drive_launch_gate, planted_dev_green, planted_over_budget,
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

// ---------------------------------------------------------------------------
// W31 — the §4.3 runner-class launch gate. Quoted from
// `docs/ARCHITECTURE.md` §4.3 (the acceptance W31 pins):
//
// > "3 warmup runs discarded; 20 measured reps; report p50 and p99; gate
// >  tolerance ±10% (blaze rule)."
// > "**Hardware classes.** … `REF-MAC`: Apple Silicon … Sandbox-class
// >  runners may produce *development* numbers, but every launch gate
// >  (G6) requires REF-MAC."
//
// §5 order W31 ("Bounds harness full + launch checklist") closes with the
// G6 gate: "**G6 gate (launch):** every bound measured within 10% on
// REF-MAC". The W02 skeleton recorded bench pass/fail rows; W31 wires the
// measured µs rows and the runner-class launch verdict into the same
// harness (`crates/xtask/src/bounds.rs` names the gap in its own doc).
// The decision core stays here, beside [`drive_bounds`], per the
// workspace's core-plus-real-edge pattern.
// ---------------------------------------------------------------------------

/// The launch gate refuses to claim green on a sandbox runner, even with a
/// perfectly clean report: §4.3 reserves G6 for REF-MAC, and a
/// runner-class-blind checker — the planted bug — would call this green.
#[test]
fn a_dev_sandbox_run_never_claims_launch_green() {
    let clean = bounds_fixture();
    let dev = drive_launch_gate(RunnerClass::DevSandbox, &clean);
    assert_eq!(
        dev.verdict,
        LaunchGateVerdict::PendingRefMac,
        "a DEV-SANDBOX run is recorded, never launch-claiming: {:?}",
        dev.verdict
    );
    assert_ne!(
        dev.verdict,
        planted_dev_green(),
        "the forged verdict a runner-class-blind checker emits must not survive"
    );
    assert!(
        dev.violations.is_empty() && dev.within_budget.len() == Metric::ALL.len(),
        "the row facts ride along even when the claim is withheld"
    );
}

/// On REF-MAC the gate binds both ways: a clean report claims green, a
/// breached report names the launch dead — the class gate never softens a
/// real violation.
#[test]
fn the_ref_mac_class_binds_the_gate() {
    let clean = bounds_fixture();
    let green = drive_launch_gate(RunnerClass::RefMac, &clean);
    assert_eq!(green.verdict, LaunchGateVerdict::Green);
    assert_eq!(green.violations, Vec::<BoundsViolation>::new());

    let planted = planted_over_budget();
    let breached = drive_launch_gate(RunnerClass::RefMac, &planted);
    assert_eq!(breached.verdict, LaunchGateVerdict::Breached);
    assert_eq!(
        breached.violations, planted.violations,
        "violations carried"
    );
}

/// A sandbox runner with breached rows stays `PendingRefMac` — the claim is
/// structurally unavailable — but the report still carries every violation,
/// so the development numbers are recorded, never laundered.
#[test]
fn the_dev_verdict_still_carries_the_row_facts() {
    let planted = planted_over_budget();
    let dev = drive_launch_gate(RunnerClass::DevSandbox, &planted);
    assert_eq!(dev.verdict, LaunchGateVerdict::PendingRefMac);
    assert_eq!(
        dev.violations, planted.violations,
        "breached rows are recorded on a DEV runner, not dropped"
    );
    assert!(dev.within_budget.len() < Metric::ALL.len());
}

/// The class labels are the plan's hardware-class names (§4.3), and only
/// REF-MAC gates a launch.
#[test]
fn runner_classes_match_the_plan_names_and_gate_rule() {
    assert_eq!(RunnerClass::RefMac.label(), "REF-MAC");
    assert_eq!(RunnerClass::DevSandbox.label(), "DEV-SANDBOX");
    assert!(
        RunnerClass::RefMac.gates_launch(),
        "§4.3: G6 requires REF-MAC"
    );
    assert!(
        !RunnerClass::DevSandbox.gates_launch(),
        "§4.3: sandbox runners record development numbers only"
    );
}

/// The verdict labels are stable report tokens, and the gate report keeps
/// [`BoundsReport`]'s shape — `drive_bounds` stays the row oracle,
/// `drive_launch_gate` only rules on the claim.
#[test]
fn the_launch_gate_composes_over_drive_bounds() {
    assert_eq!(LaunchGateVerdict::Green.label(), "green");
    assert_eq!(LaunchGateVerdict::PendingRefMac.label(), "pending-ref-mac");
    assert_eq!(LaunchGateVerdict::Breached.label(), "breached");
    let measurements = bounds_fixture_measurements();
    let report = drive_bounds(&measurements);
    let dev = drive_launch_gate(RunnerClass::DevSandbox, &report);
    assert_eq!(dev.violations, Vec::<BoundsViolation>::new());
    assert_eq!(dev.within_budget, report.within_budget);
}

/// At-budget measurements, as [`bounds_fixture`] would produce them.
fn bounds_fixture_measurements() -> Vec<Measurement> {
    Metric::ALL
        .iter()
        .map(|&metric| Measurement {
            metric,
            measured_us: metric.budget_us(),
        })
        .collect()
}
