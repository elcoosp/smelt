//! The §5 W31 launch-gate demo: the measured µs rows judged by the blaze
//! rule, the §4.3 runner-class verdict over the launch claim (a
//! DEV-SANDBOX run is recorded, `pending-ref-mac`, never green), the W31
//! checklist's honest states on the real workspace tree, and the two
//! planted controls the gate must catch.
//!
//! Run: `cargo run -p xtask --example launch_demo` — everything here is
//! the sans-IO decision layer; the real probe and bench edges are what
//! the `xtask bounds [--check]` command runs (see `src/bounds.rs`).

// The load-bearing `extern crate` block every target that links
// `smelt-driver` needs: the driver drives the pinned nightly's
// `rustc_private` libraries, and the linkage must reach every final
// binary the crate graph produces.
#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::{Path, PathBuf};

use smelt_cas::{
    LaunchGateVerdict, Measurement, Metric, RunnerClass, bounds_fixture, drive_launch_gate,
    planted_dev_green, planted_over_budget,
};
use xtask::bounds::{
    checklist_complete, launch_section, measurement_rows, planted_ready_checklist,
};

fn main() {
    println!("§5 W31 — the bounds harness's launch half (§4.3 runner-class gate):");

    // The honest at-budget fixture: green only where §4.3 allows the claim.
    let honest = bounds_fixture();
    assert!(
        honest.violations.is_empty(),
        "at-budget fixture: {:?}",
        honest.violations
    );
    let dev = drive_launch_gate(RunnerClass::DevSandbox, &honest);
    let mac = drive_launch_gate(RunnerClass::RefMac, &honest);
    assert_eq!(dev.verdict, LaunchGateVerdict::PendingRefMac);
    assert_eq!(mac.verdict, LaunchGateVerdict::Green);
    assert_ne!(
        dev.verdict,
        planted_dev_green(),
        "the runner-class-blind green must be refused on DEV"
    );
    println!(
        "  clean report:  DEV-SANDBOX → {} / REF-MAC → {}  (planted green refused)",
        dev.verdict.label(),
        mac.verdict.label()
    );

    // A reference-class breach binds: the rows carry, the gate is dead.
    let planted = planted_over_budget();
    let breached = drive_launch_gate(RunnerClass::RefMac, &planted);
    assert_eq!(breached.verdict, LaunchGateVerdict::Breached);
    assert_eq!(breached.violations, planted.violations);
    println!(
        "  breached report on REF-MAC → {} ({} violations carried)",
        breached.verdict.label(),
        breached.violations.len()
    );

    // The measured µs rows: at-budget readings judge `within`; rows this
    // runner has no reading for stay honestly `unmeasured`.
    let measurements: Vec<Measurement> = Metric::ALL
        .iter()
        .map(|&metric| Measurement {
            metric,
            measured_us: metric.budget_us(),
        })
        .collect();
    let rows = measurement_rows(&measurements);
    assert!(rows.iter().all(|row| row.status == "within"));
    let half: Vec<Measurement> = measurements
        .iter()
        .filter(|m| m.metric == Metric::NoOpRebuild)
        .copied()
        .collect();
    let rows = measurement_rows(&half);
    let unmeasured = rows.iter().filter(|row| row.status == "unmeasured").count();
    println!(
        "  µs rows: {} judged, {unmeasured} honestly unmeasured on a partial reading set",
        rows.len()
    );

    // The checklist on the real workspace tree, sans probe and sans bench
    // verdict (those are the `xtask bounds` command's real edges): the
    // filesystem clauses probe for real, the class-gated and external
    // clauses stay open, and the checklist never claims complete here.
    let root = workspace_root();
    let launch = launch_section(&root, None, false);
    assert_eq!(launch.runner_class, "DEV-SANDBOX");
    assert_eq!(launch.verdict, "pending-ref-mac");
    println!(
        "  launch: {} on {} — checklist:",
        launch.verdict, launch.runner_class
    );
    for row in &launch.checklist {
        match row.state.reason() {
            Some(reason) => println!("    {} — {} ({reason})", row.name, row.state.label()),
            None => println!("    {} — {}", row.name, row.state.label()),
        }
    }
    assert!(
        !checklist_complete(&launch.checklist),
        "§4.3: a DEV-SANDBOX checklist never closes"
    );

    // The forged all-Ready list a state-blind checker would emit — the
    // shape the predicate must refuse when the honest rows are open.
    let forged = planted_ready_checklist();
    assert!(checklist_complete(&forged));
    println!("  planted all-Ready checklist built; the predicate tells it from the honest one");
}

/// The workspace root from this example's own manifest path (mirrors the
/// `xtask` binary's rule).
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}
