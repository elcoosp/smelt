//! W15 acceptance (`docs/ARCHITECTURE.md` §5, Phase P2) — the gate
//! harness's own tests: the stage registry is the plan's, the audit has
//! teeth, and the why-verdict core holds both directions of the
//! explanation contract. These drive the same library surface
//! `xtask gate g2` runs (the binary is the argv edge only).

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
    GateUnitWhy, STAGES, StageAudit, StageRow, WhyVerdict, audit_stages, gate_verdict,
    planted_missing_stage, planted_unexplained_rerun, render_stages, why_explains_every_rerun,
};

/// §5 W15, deliverable list: the registry carries exactly the plan's
/// three gates, in plan order, each cited and bound to the test target
/// the harness owns. This is the audit's honest input, so the audit must
/// call it clean.
#[test]
fn the_registry_names_the_plans_three_deliverables() {
    let audit = audit_stages(&STAGES);
    assert_eq!(
        audit,
        StageAudit::Clean,
        "the shipped registry is the plan's"
    );
    let ids: Vec<&str> = STAGES.iter().map(|stage| stage.id).collect();
    assert_eq!(ids, ["identity", "fallback", "why"], "plan order");
    let commands: Vec<&str> = STAGES.iter().map(|stage| stage.command).collect();
    assert!(
        commands[0].contains("--test m2_gate_identity"),
        "the identity stage pins the driver's identity test: {}",
        commands[0]
    );
    assert!(
        commands[1].contains("--test m2_gate_fallback"),
        "the fallback stage pins the plugin's fallback test: {}",
        commands[1]
    );
    assert!(
        commands[2].contains("--test m2_gate_why"),
        "the why stage pins the driver's why test: {}",
        commands[2]
    );
    for stage in &STAGES {
        assert!(
            !stage.deliverable.is_empty(),
            "every stage cites its deliverable"
        );
    }
    let rendered = render_stages(&STAGES);
    for needle in [
        "identity",
        "fallback",
        "why",
        "m2_gate_identity",
        "CORPUS-50",
    ] {
        assert!(
            rendered.contains(needle),
            "the rendered table names the reviewer's anchors: {needle}"
        );
    }
}

/// §3.7: a check without a planted bug lacks teeth. The planted registry
/// drops the why stage — exactly the failure mode a gate harness exists
/// to prevent — and the audit must catch it, by name.
#[test]
fn a_dropped_stage_is_caught_by_the_audit() {
    let planted = planted_missing_stage();
    assert_eq!(planted.len(), 2, "the plant drops exactly one stage");
    let audit = audit_stages(&planted);
    let StageAudit::Findings(findings) = audit else {
        panic!("the audit must catch the dropped stage");
    };
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("`why` stage is missing")),
        "the finding names the dropped stage: {findings:?}"
    );
}

/// The honest CORPUS-50-shaped cascade (§4.3's warm-edit shape: a leaf
/// edit reruns the leaf; a root edit cascades through the dependents'
/// `deps` group) explains every rerun and keeps every reuse silent.
#[test]
fn the_honest_cascade_explains_every_rerun() {
    let mut units = Vec::new();
    for index in 0..50_usize {
        let name = format!("c{index:03}");
        let (rebuilt, groups) = match index {
            // The edited root: its own source changed.
            0 => (true, vec!["source".to_owned()]),
            // Layer-1 dependents read the root's metadata: deps changed.
            1..=3 => (true, vec!["deps".to_owned()]),
            // Everything deeper reuses: its recorded reads did not change.
            _ => (false, Vec::new()),
        };
        units.push(GateUnitWhy {
            name,
            rebuilt,
            changed_groups: groups,
        });
    }
    assert_eq!(
        why_explains_every_rerun(&units),
        WhyVerdict::Clean,
        "every rerun carries its changed group, every reuse is silent"
    );
}

/// §3.7, planted: one rerun with an empty explanation — the answer
/// `smelt why` must never produce honestly (§3.6 invariant 1: a key
/// missing an input is a bug). The verdict must name it, and nothing
/// else.
#[test]
fn an_unexplained_rerun_is_caught() {
    let planted = planted_unexplained_rerun();
    let verdict = why_explains_every_rerun(&planted);
    let WhyVerdict::Unexplained(findings) = verdict else {
        panic!("the planted unexplained rerun must be caught");
    };
    assert_eq!(
        findings,
        vec!["c003: rerun unexplained".to_owned()],
        "only the planted unit is named: {findings:?}"
    );
}

/// The over-invalidation direction (INV-02): a reuse carrying a changed
/// group is a phantom explanation — `smelt why` would be guessing, which
/// §1.4 forbids ("Answers from recorded reads, never guessing").
#[test]
fn a_phantom_explanation_is_caught() {
    let units = vec![
        GateUnitWhy {
            name: "liba".to_owned(),
            rebuilt: false,
            changed_groups: vec!["source".to_owned()],
        },
        GateUnitWhy {
            name: "libb".to_owned(),
            rebuilt: true,
            changed_groups: vec!["deps".to_owned()],
        },
    ];
    let verdict = why_explains_every_rerun(&units);
    let WhyVerdict::Unexplained(findings) = verdict else {
        panic!("a phantom explanation must be caught");
    };
    assert_eq!(
        findings,
        vec!["liba: reuse explained (phantom)".to_owned()],
        "the phantom names the lying reuse: {findings:?}"
    );
}

/// The gate's final verdict composes the audit and the stage rows: every
/// stage green and a clean audit is green; any red stage fails with its
/// command named.
#[test]
fn the_gate_verdict_composes_audit_and_rows() {
    let rows = |passed: bool| -> Vec<StageRow> {
        STAGES
            .iter()
            .map(|stage| StageRow {
                id: stage.id,
                command: stage.command.to_owned(),
                passed,
                duration_us: 1,
            })
            .collect()
    };
    let audit = audit_stages(&STAGES);
    assert_eq!(
        gate_verdict(&audit, &rows(true)),
        Ok(()),
        "all-green rows and a clean audit pass the gate"
    );
    let failures = gate_verdict(&audit, &rows(false)).expect_err("a red stage fails the gate");
    assert_eq!(
        failures.len(),
        STAGES.len(),
        "every red stage is named with its command"
    );
    let planted = planted_missing_stage();
    let planted_audit = audit_stages(&planted);
    assert!(
        gate_verdict(&planted_audit, &rows(true)).is_err(),
        "a registry missing a stage fails the gate even with green rows"
    );
}
