//! W20 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3) — the row-M3 gate
//! harness's own tests: the stage registry is the plan's, the audit has
//! teeth, and the verdict holds. These drive the same library surface
//! `xtask gate g3` runs (the binary is the argv edge only).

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

use xtask::gate::{
    G3_STAGES, StageAudit, StageRow, audit_g3_stages, gate_verdict, planted_missing_g3_stage,
    render_stages,
};

/// §5 W20's acceptance clauses, as the registry: two stages in acceptance
/// order, each cited and bound to the test target the harness owns. The
/// audit must call the shipped registry clean.
#[test]
fn the_registry_names_the_plans_two_acceptance_clauses() {
    let audit = audit_g3_stages(&G3_STAGES);
    assert_eq!(
        audit,
        StageAudit::Clean,
        "the shipped registry is the plan's"
    );
    let ids: Vec<&str> = G3_STAGES.iter().map(|stage| stage.id).collect();
    assert_eq!(ids, ["run-build", "hot-edit"], "acceptance order");
    let commands: Vec<&str> = G3_STAGES.iter().map(|stage| stage.command).collect();
    assert!(
        commands[0].contains("--test m3_run_real"),
        "the run-build stage pins the command's cold-path test: {}",
        commands[0]
    );
    assert!(
        commands[1].contains("--test m3_run_hot"),
        "the hot-edit stage pins the loop's test: {}",
        commands[1]
    );
    for stage in &G3_STAGES {
        assert!(
            !stage.deliverable.is_empty(),
            "every stage cites its deliverable"
        );
    }
    let rendered = render_stages(&G3_STAGES);
    for needle in [
        "run-build",
        "hot-edit",
        "m3_run_real",
        "m3_run_hot",
        "CORPUS-2",
    ] {
        assert!(
            rendered.contains(needle),
            "the rendered table names the reviewer's anchors: {needle}"
        );
    }
}

/// §3.7: a check without a planted bug lacks teeth. The planted registry
/// drops the hot-edit stage — exactly the failure mode a gate harness
/// exists to prevent (a run command that builds and executes but never
/// hot-patches would report G3 green) — and the audit must catch it, by
/// name.
#[test]
fn a_dropped_stage_is_caught_by_the_audit() {
    let planted = planted_missing_g3_stage();
    assert_eq!(planted.len(), 1, "the plant drops exactly one stage");
    let audit = audit_g3_stages(&planted);
    let StageAudit::Findings(findings) = audit else {
        panic!("the audit must catch the dropped stage");
    };
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("`hot-edit` stage is missing")),
        "the finding names the dropped stage: {findings:?}"
    );

    // The audit also refuses a stage the plan never named — a harness that
    // registers more than the plan asks is inventing acceptance criteria.
    let mut extra = G3_STAGES.to_vec();
    extra.push(xtask::gate::Stage {
        id: "invented",
        deliverable: "a stage no plan deliverable names",
        command: "cargo test --workspace",
    });
    let audit = audit_g3_stages(&extra);
    let StageAudit::Findings(findings) = audit else {
        panic!("the audit must catch an unnamed stage");
    };
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("no plan deliverable names")),
        "the finding names the invented stage: {findings:?}"
    );
}

/// The g3 verdict: green when the audit is clean and both stages' edges
/// passed; red otherwise, naming every failure.
#[test]
fn the_verdict_holds_both_directions() {
    let rows = |passed: [bool; 2]| -> Vec<StageRow> {
        G3_STAGES
            .iter()
            .enumerate()
            .map(|(index, stage)| StageRow {
                id: stage.id,
                command: stage.command.to_owned(),
                passed: passed[index],
                duration_us: 1,
            })
            .collect()
    };
    assert_eq!(
        gate_verdict(&audit_g3_stages(&G3_STAGES), &rows([true, true])),
        Ok(()),
        "both stages green, audit clean"
    );
    let red = gate_verdict(&audit_g3_stages(&G3_STAGES), &rows([true, false]))
        .expect_err("a red stage is a red gate");
    assert!(
        red.iter().any(|failure| failure.contains("hot-edit")),
        "the verdict names the red stage: {red:?}"
    );
    let audit = audit_g3_stages(&planted_missing_g3_stage());
    let red = gate_verdict(&audit, &rows([true, true])).expect_err("a bad registry is a red gate");
    assert!(
        red.iter().any(|failure| failure.contains("hot-edit")),
        "the verdict carries the audit finding: {red:?}"
    );
}
