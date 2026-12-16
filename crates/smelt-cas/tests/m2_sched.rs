//! M2 `smelt-driver` two-phase FE/CG scheduler acceptance tests.
//!
//! These pin the plan's §2.3.6 "Two-phase FE/CG DAG scheduler" and §2.3.2
//! "Crash recovery" specs, quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! §2.3.6:
//! > "Each crate = two nodes: `FE` (front-end→metadata) and `CG` (codegen→ingots).
//! >  **Edge A→B gates `B.FE` on `A.FE` (metadata), NOT on `A.CG`** — so `A.CG`
//! >  overlaps `B.FE`."
//! > "**P-cores ← `FE`** (typeck is latency-critical); **E-cores ← `CG`/link/IO**."
//!
//! §2.3.2:
//! > "On abnormal exit: reschedule the affected unit on another worker; discard
//! >  any uncommitted session output (CAS commit is atomic, so partial work is
//! >  never visible)."
//!
//! The first test pins the acceptance criterion: `B.FE` starts the moment every
//! dependency's FE is done, while `A.CG` is still running — the overlap the
//! edge rule exists to create. The planted controls re-run the schedule with
//! the forbidden edge (`B.FE` gated on `A.CG`) and with a crashed unit's
//! partial output treated as committed; §3.7: "If a mutation survives, the
//! test lacks teeth and is fixed before the feature lands."

use smelt_cas::{
    Class, Phase, SchedViolation, dag_schedule, drive_sched, node, planted_partial_visible,
    planted_wrong_edge,
};

/// §2.3.6 fixture: a 4-crate cascade — 0 → {1, 2} → 3 — the shape §4.1 prices
/// as the "50-crate cascade". Dependency adjacency: crates each unit gates on.
const UNITS: [&[usize]; 4] = [&[], &[0], &[0], &[1, 2]];

#[test]
fn fe_gates_on_metadata_never_on_codegen() {
    let report = dag_schedule();
    assert_eq!(
        report.violations,
        Vec::new(),
        "the honest schedule must satisfy §2.3.6"
    );
    // FE0 finishes at step 0; FE1 must start at step 1 — not wait for CG0.
    let fe0 = node(Phase::Fe, 0);
    let fe1 = node(Phase::Fe, 1);
    let cg0 = node(Phase::Cg, 0);
    let fe0_done = report
        .runs
        .iter()
        .find(|run| run.node == fe0 && !run.crashed)
        .expect("FE0 ran")
        .step;
    let fe1_start = report
        .runs
        .iter()
        .find(|run| run.node == fe1)
        .expect("FE1 ran")
        .step;
    let cg0_start = report
        .runs
        .iter()
        .find(|run| run.node == cg0)
        .expect("CG0 ran")
        .step;
    assert_eq!(fe0_done, 0);
    assert_eq!(
        fe1_start,
        fe0_done + 1,
        "§2.3.6: B.FE gates on A.FE, never on A.CG"
    );
    assert_eq!(fe1_start, cg0_start, "§2.3.6: A.CG must overlap B.FE");
}

#[test]
fn fe_runs_on_p_cores_and_cg_on_e_cores() {
    let report = dag_schedule();
    for run in &report.runs {
        let want = if run.node % 2 == 0 {
            Class::P
        } else {
            Class::E
        };
        assert_eq!(run.class, want, "§2.3.6 QoS: P-cores ← FE, E-cores ← CG");
    }
}

#[test]
fn crash_discards_partial_output_and_reschedules() {
    let fe0 = node(Phase::Fe, 0);
    let report = drive_sched(&UNITS, &[fe0], false, false);
    assert_eq!(
        report.violations,
        Vec::new(),
        "a crash must recover cleanly"
    );
    let fe0_runs: Vec<_> = report
        .runs
        .iter()
        .filter(|run| run.node == fe0)
        .map(|run| (run.step, run.crashed))
        .collect();
    assert_eq!(
        fe0_runs,
        vec![(0, true), (1, false)],
        "the crashed run is discarded and the unit re-runs to completion"
    );
    // Dependents may only start after the successful finish (step 1).
    let fe1_start = report
        .runs
        .iter()
        .find(|run| run.node == node(Phase::Fe, 1))
        .expect("FE1 ran")
        .step;
    assert_eq!(fe1_start, 2, "no dependent observes the partial run");
    assert_eq!(report.makespan, 5);
}

#[test]
fn planted_wrong_edge_loses_the_overlap_and_is_caught() {
    let report = planted_wrong_edge();
    assert!(
        report.violations.contains(&SchedViolation::LostOverlap),
        "gating B.FE on A.CG must be caught"
    );
    let fe1_start = report
        .runs
        .iter()
        .find(|run| run.node == node(Phase::Fe, 1))
        .expect("FE1 ran")
        .step;
    assert_eq!(
        fe1_start, 2,
        "the wrong edge makes FE1 wait for CG0 (step 1) instead of FE0 (step 0)"
    );
    assert_eq!(
        report.makespan, 6,
        "the wrong edge cascades: FE3 also waits for CG1/CG2, costing two steps"
    );
}

#[test]
fn planted_partial_visible_is_caught() {
    let report = planted_partial_visible();
    assert!(
        report.violations.contains(&SchedViolation::PartialVisible),
        "treating a crashed unit as committed must be caught"
    );
    assert!(
        report.violations.contains(&SchedViolation::Race),
        "dependents that started on partial output raced an unfinished gate"
    );
    assert!(
        report.makespan < 5,
        "the fake recovery cheats the honest crash recovery's makespan of 5"
    );
}

#[test]
fn a_wide_fanout_never_stalls_or_deadlocks() {
    // A 10-unit star: unit 0 is the root (no deps), units 1..9 each gate on
    // unit 0.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new()];
    for _ in 1..10 {
        adj.push(vec![0]);
    }
    let refs: Vec<&[usize]> = adj.iter().map(Vec::as_slice).collect();
    let report = drive_sched(&refs, &[], false, false);
    assert_eq!(
        report.violations,
        Vec::new(),
        "a wide fanout must schedule cleanly"
    );
    assert_eq!(report.runs.len(), 20, "every node of the star ran");
}

#[test]
fn a_gate_cycle_stalls_instead_of_hanging() {
    // Units 0 and 1 gate on each other — malformed input the oracle bounds.
    let cycle: [&[usize]; 2] = [&[1], &[0]];
    let report = drive_sched(&cycle, &[], false, false);
    assert_eq!(report.violations, vec![SchedViolation::Stalled]);
}
