//! W31 acceptance (`docs/ARCHITECTURE.md` §5, Phase P6) — the bounds
//! harness's launch half: the measured §4.1 µs rows, the §4.3
//! runner-class launch verdict, and the launch checklist, wired into the
//! same `perf/bounds.json` report. These drive the same library surface
//! `xtask bounds [--check]` runs (the binary is the argv edge only).
//!
//! §5 order W31, quoted:
//!
//! > "Deliverables: every §4.1 row measured on CORPUS-RG/CORPUS-300 at
//! >  REF-MAC within ±10%; forge baseline re-measured (D-09); README/demo/
//! >  release workflow complete; `perf/bounds.json` published. Acceptance:
//! >  `cargo run -p xtask -- bounds --check` green; no-op ≤0.5 ms; warm
//! >  edit ≤2 ms typical on CORPUS-RG."
//!
//! §4.3, the protocol the probe follows and the class rule the verdict
//! enforces:
//!
//! > "3 warmup runs discarded; 20 measured reps; report p50 and p99; gate
//! >  tolerance ±10% (blaze rule)."
//! > "Sandbox-class runners may produce *development* numbers, but every
//! >  launch gate (G6) requires REF-MAC."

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

use std::fs;
use std::path::PathBuf;

use smelt_cas::{Measurement, Metric};
use xtask::bounds::{
    ChecklistState, CorpusProbe, PERF_JSON, RunnerContext, budget_rows, checklist_complete,
    launch_checklist, launch_section, measurement_rows, planted_ready_checklist, probe_no_op,
    report_json, write_report,
};

/// At-budget readings for every §4.1 row.
fn at_budget() -> Vec<Measurement> {
    Metric::ALL
        .iter()
        .map(|&metric| Measurement {
            metric,
            measured_us: metric.budget_us(),
        })
        .collect()
}

/// A fixture workspace root carrying the launch checklist's real probes:
/// the release workflow and the plan's command demos.
fn fixture_root() -> PathBuf {
    // A per-call unique root: this file's tests run as parallel threads of
    // one process, and a shared pid-only name made every call
    // `remove_dir_all` the others' fixture mid-test — the report
    // write/read race `write_report_lands_the_full_report_at_perf_bounds_json`
    // flaked on. Each call lays out and owns its own tree.
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("smelt-xtask-w31-{}-{call}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".github/workflows")).expect("fixture root lays out");
    fs::write(
        dir.join(".github/workflows/release.yml"),
        b"name: release\n",
    )
    .expect("fixture workflow writes");
    for demo in [
        "crates/smelt/examples/du_command_demo.rs",
        "crates/smelt/examples/run_demo.rs",
        "crates/smelt/examples/release_export_demo.rs",
        "crates/smelt/examples/gc_command_demo.rs",
        "crates/smelt/examples/test_command_demo.rs",
        "crates/smelt/examples/watch_demo.rs",
    ] {
        let path = dir.join(demo);
        fs::create_dir_all(path.parent().expect("demo parent")).expect("demo dir lays out");
        fs::write(path, b"fn main() {}\n").expect("demo writes");
    }
    dir
}

#[test]
fn measurement_rows_judge_each_row_by_the_blaze_rule() {
    // At budget every row is within; past the blaze limit it is over; past
    // a §4.2 hard gate it is gate — and a row with no reading stays
    // honestly unmeasured, never silently passed.
    let rows = measurement_rows(&at_budget());
    assert_eq!(rows.len(), Metric::ALL.len(), "one row per §4.1 metric");
    assert!(
        rows.iter()
            .all(|row| row.status == "within" && row.measured_us.is_some()),
        "at-budget rows are within: {rows:?}"
    );
    assert_eq!(rows[0].metric, Metric::NoOpRebuild.label(), "§4.1 order");
    assert_eq!(rows[0].budget_us, 200, "the §4.1 bound rides along");

    let mut over = at_budget();
    for measurement in &mut over {
        measurement.measured_us = measurement.metric.limit_us() + 1;
    }
    let rows = measurement_rows(&over);
    assert!(
        rows.iter().all(|row| row.status == "over"),
        "limit + 1 µs is over on every row: {rows:?}"
    );

    let mut gated = at_budget();
    for measurement in &mut gated {
        if measurement.metric == Metric::WarmEdit {
            measurement.measured_us = 2_500;
        }
    }
    let rows = measurement_rows(&gated);
    let warm = rows
        .iter()
        .find(|row| row.metric == Metric::WarmEdit.label())
        .expect("the warm row lists");
    assert_eq!(warm.status, "gate", "2.5 ms crosses the §4.2 2 ms gate");
    assert_eq!(warm.hard_gate_us, Some(2_000));

    let partial: Vec<Measurement> = at_budget()
        .into_iter()
        .filter(|m| m.metric != Metric::Cascade50)
        .collect();
    let rows = measurement_rows(&partial);
    let cascade = rows
        .iter()
        .find(|row| row.metric == Metric::Cascade50.label())
        .expect("the cascade row lists");
    assert_eq!(
        cascade.status, "unmeasured",
        "no reading is recorded as such"
    );
    assert_eq!(cascade.measured_us, None);
}

#[test]
fn the_no_op_probe_measures_the_real_seam_p50_and_p99() {
    // §4.3 protocol: warmups discarded, 20 measured reps, p50 and p99 —
    // over the real §2.1 no-op seam (a live inotify watcher, a committed
    // certificate, one CAS probe per call), not a fixture.
    let probe = probe_no_op().expect("the real no-op seam measures");
    assert_eq!(probe.reps, 20, "§4.3: 20 measured reps");
    assert_eq!(probe.warmups_discarded, 3, "§4.3: 3 warmups discarded");
    assert!(probe.p50_us >= 1, "a real reading, not a zero: {probe:?}");
    assert!(probe.p99_us >= probe.p50_us, "p99 bounds p50: {probe:?}");
    assert!(
        probe.p50_us <= 500,
        "§4.2 hard gate — no-op ≤0.5 ms: {probe:?}"
    );
}

#[test]
fn the_report_carries_measurements_launch_and_checklist_sections() {
    let probe = probe_no_op().ok();
    let root = fixture_root();
    let context = RunnerContext::detect(&root);
    let launch = launch_section(&root, probe.as_ref(), true);
    let json = report_json(&context, &[], &budget_rows(), &launch);
    let again = report_json(&context, &[], &budget_rows(), &launch);
    assert_eq!(json, again, "INV-03: two renders are byte-identical");
    assert!(json.contains("\"measurements\""), "the µs rows landed");
    assert!(json.contains("\"metric\": \"no-op rebuild\""));
    assert!(
        json.contains("\"status\": \"unmeasured\""),
        "REF-gated rows stay honestly unmeasured: the plan measures them at REF-MAC"
    );
    assert!(json.contains("\"launch\""), "the launch verdict landed");
    assert!(json.contains("\"runner_class\": \"DEV-SANDBOX\""));
    assert!(
        json.contains("\"verdict\": \"pending-ref-mac\""),
        "§4.3: a sandbox run never claims green: {json}"
    );
    assert!(json.contains("\"checklist\""), "the checklist landed");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn write_report_lands_the_full_report_at_perf_bounds_json() {
    let probe = probe_no_op().ok();
    let root = fixture_root();
    let context = RunnerContext::detect(&root);
    let launch = launch_section(&root, probe.as_ref(), true);
    let perf = root.join("perf");
    let path =
        write_report(&perf, &context, &[], &budget_rows(), &launch).expect("the report writes");
    assert!(path.ends_with(PERF_JSON), "the §4.3 path: {path:?}");
    let text = fs::read_to_string(&path).expect("the report reads");
    assert!(text.contains("\"measurements\""));
    assert!(text.contains("\"launch\""));
    assert!(text.contains("\"checklist\""));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_launch_checklist_probes_the_real_surface() {
    // Every W31 deliverable clause is a checkable row: the release
    // workflow and the command demos are probed on the real filesystem.
    let root = fixture_root();
    let rows = launch_checklist(&root, true, true, &CorpusProbe::default());
    let state = |name: &str| -> ChecklistState {
        rows.iter().find(|row| row.name == name).map_or_else(
            || panic!("row {name} missing: {rows:?}"),
            |row| row.state.clone(),
        )
    };
    assert!(matches!(
        state("release workflow present"),
        ChecklistState::Ready
    ));
    assert!(matches!(
        state("command demos present"),
        ChecklistState::Ready
    ));
    assert!(matches!(state("cas benches green"), ChecklistState::Ready));
    assert!(matches!(
        state("µs rows measured on this runner"),
        ChecklistState::Ready
    ));
    // The class-gated and external rows stay honest — a DEV runner cannot
    // close them, so the checklist is never complete here.
    assert!(matches!(
        state("REF-MAC bound rows"),
        ChecklistState::Pending(_)
    ));
    assert!(matches!(
        state("forge baseline (D-09)"),
        ChecklistState::NotRun(_)
    ));
    assert!(
        !checklist_complete(&rows),
        "§4.3: a DEV-SANDBOX checklist is never complete"
    );

    // A root missing the workflow and demos fails those rows.
    let bare = std::env::temp_dir().join(format!("smelt-xtask-w31-bare-{}", std::process::id()));
    let _ = fs::remove_dir_all(&bare);
    fs::create_dir_all(&bare).expect("bare root lays out");
    let rows = launch_checklist(&bare, false, false, &CorpusProbe::default());
    let state = |name: &str| -> ChecklistState {
        rows.iter().find(|row| row.name == name).map_or_else(
            || panic!("row {name} missing: {rows:?}"),
            |row| row.state.clone(),
        )
    };
    assert!(matches!(
        state("release workflow present"),
        ChecklistState::NotRun(_)
    ));
    assert!(matches!(
        state("command demos present"),
        ChecklistState::NotRun(_)
    ));
    assert!(matches!(
        state("cas benches green"),
        ChecklistState::NotRun(_)
    ));
    let _ = fs::remove_dir_all(&bare);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn planted_ready_checklist_is_the_forged_complete_list() {
    // The planted control: the checklist a state-blind checker would emit —
    // every row Ready, including the forge baseline that never ran. The
    // predicate must tell the forged list from the honest one, and the
    // forgery must differ from the honest surface in exactly the rows the
    // honest one refuses to close.
    let root = fixture_root();
    let honest = launch_checklist(&root, true, true, &CorpusProbe::default());
    assert!(
        !checklist_complete(&honest),
        "the honest DEV-SANDBOX checklist is not complete"
    );
    let planted = planted_ready_checklist();
    assert_eq!(
        planted.len(),
        honest.len(),
        "the forged list has the plan's rows, forged Ready"
    );
    for (forged, honest_row) in planted.iter().zip(honest.iter()) {
        assert_eq!(forged.name, honest_row.name, "same rows, forged states");
        assert!(
            matches!(forged.state, ChecklistState::Ready),
            "the forged row is Ready: {}",
            forged.name
        );
    }
    assert!(
        checklist_complete(&planted),
        "the forged list is the shape a naive checker accepts"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn launch_section_composes_the_probe_rows_and_the_class_verdict() {
    let root = fixture_root();
    let probe = probe_no_op().ok();
    let launch = launch_section(&root, probe.as_ref(), true);
    assert_eq!(launch.runner_class, "DEV-SANDBOX");
    assert_eq!(launch.verdict, "pending-ref-mac");
    let noop = launch
        .measurements
        .iter()
        .find(|row| row.metric == Metric::NoOpRebuild.label())
        .expect("the no-op row lists");
    assert_eq!(noop.status, "within", "the real reading clears its bound");
    assert_eq!(
        noop.measured_us,
        probe.as_ref().map(|p| p.p50_us),
        "the row records the probe's p50"
    );
    assert_eq!(
        noop.p99_us,
        probe.as_ref().map(|p| p.p99_us),
        "§4.3: p99 rides along"
    );
    // `LaunchSection` is the report's launch half; `checklist_complete`
    // still refuses on the class-gated rows.
    assert!(!checklist_complete(&launch.checklist));
    let _ = fs::remove_dir_all(&root);
}
