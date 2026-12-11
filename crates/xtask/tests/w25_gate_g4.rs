//! W25 acceptance (`docs/ARCHITECTURE.md` §5, Phase P4) — the row-M4
//! cross-host byte-identity gate harness's own tests: the stage registry
//! is the plan's, the audit has teeth, and the target-normalization rules
//! catch a planted leak. These drive the same library surface
//! `xtask gate g4` runs (the binary is the argv edge only).
//!
//! The gate this file pins, quoted from §5 order W25:
//!
//! > "Deliverables: target-normalization rules (endianness, path
//! >  stripping, UUID derivation) proven across macOS/Linux for identical
//! >  inputs. Acceptance: `cargo run -p xtask -- gate g4` — same CORPUS-2
//! >  inputs ⇒ identical release bytes on both CI lanes."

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

use std::path::Path;

use xtask::gate::{
    G4_STAGES, ReleaseFacts, ReleaseIdentity, StageAudit, StageRow, audit_g4_stages,
    compare_release_artifacts, gate_verdict, planted_missing_g4_stage, planted_path_leak,
    render_stages,
};

/// §5 W25's deliverable clauses, as the registry: two stages in plan
/// order, each cited and bound to the test target the harness owns. The
/// audit must call the shipped registry clean.
#[test]
fn the_registry_names_the_plans_two_normalization_clauses() {
    let audit = audit_g4_stages(&G4_STAGES);
    assert_eq!(
        audit,
        StageAudit::Clean,
        "the shipped registry is the plan's"
    );
    let ids: Vec<&str> = G4_STAGES.iter().map(|stage| stage.id).collect();
    assert_eq!(ids, ["cross-checkout", "normalization"], "plan order");
    let commands: Vec<&str> = G4_STAGES.iter().map(|stage| stage.command).collect();
    assert!(
        commands[0].contains("--test m4_gate_cross_checkout"),
        "the cross-checkout stage pins the real two-build edge: {}",
        commands[0]
    );
    assert!(
        commands[1].contains("--test w25_gate_g4"),
        "the normalization stage pins the rules' own target: {}",
        commands[1]
    );
    for stage in &G4_STAGES {
        assert!(
            !stage.deliverable.is_empty(),
            "every stage cites its deliverable"
        );
    }
    let rendered = render_stages(&G4_STAGES);
    for needle in ["cross-checkout", "normalization", "CORPUS-2", "UUID"] {
        assert!(rendered.contains(needle), "the render names {needle}");
    }
}

/// The planted-bug control (§3.7): the registry must never ship without
/// the normalization stage — a gate that only compares bytes would let a
/// checkout-path leak through (the path lives in one artifact's compile
/// environment, not in the byte comparison). [`audit_g4_stages`] catches
/// it.
#[test]
fn the_audit_catches_a_dropped_normalization_stage() {
    let planted = planted_missing_g4_stage();
    assert!(
        !planted.iter().any(|stage| stage.id == "normalization"),
        "the planted registry drops the normalization stage"
    );
    assert_eq!(
        audit_g4_stages(&planted),
        StageAudit::Findings(vec![
            "the `normalization` stage is missing from the registry".to_owned()
        ]),
        "the audit refuses the planted registry"
    );
}

/// A real artifact pair at two different checkout paths, with identical
/// bytes: every target-normalization rule holds. The checkout paths are
/// deliberately unequal in length — a rule keyed on the path's shape
/// would break here, not on a neat pair.
#[test]
fn identical_bytes_at_unequal_checkouts_are_identical() {
    let checkout_a = Path::new("/work/alpha");
    let checkout_b = Path::new("/work/a-much-deeper-nest/beta-22");
    let first = ReleaseFacts {
        bytes: vec![1, 2, 3, 4, 200, 201],
        uuid: [7_u8; 32],
        ingot_count: 1,
    };
    let second = ReleaseFacts {
        bytes: first.bytes.clone(),
        uuid: first.uuid,
        ingot_count: 1,
    };
    assert_eq!(
        compare_release_artifacts(&first, &second, checkout_a, checkout_b),
        ReleaseIdentity::Identical,
        "same bytes, same UUID, same coverage: identical inputs proven"
    );
}

/// The endianness rule's form: the same logical record values must read
/// as the same bytes on any host, which is what byte equality of the
/// whole artifact proves — the encoders write LE explicitly, so a
/// big-endian host's export of the same inputs is byte-identical, and
/// the CI lanes' green verdicts are the cross-host proof.
#[test]
fn a_byte_difference_is_a_divergence_named_by_the_rules() {
    let checkout_a = Path::new("/work/alpha");
    let checkout_b = Path::new("/work/beta");
    let first = ReleaseFacts {
        bytes: vec![1, 2, 3],
        uuid: [7_u8; 32],
        ingot_count: 1,
    };
    let second = ReleaseFacts {
        bytes: vec![1, 2, 4],
        uuid: [8_u8; 32],
        ingot_count: 2,
    };
    let ReleaseIdentity::Diverged(findings) =
        compare_release_artifacts(&first, &second, checkout_a, checkout_b)
    else {
        panic!("diverging artifacts must not read as identical");
    };
    let joined = findings.join("\n");
    assert!(joined.contains("bytes"), "the byte rule speaks: {joined}");
    assert!(joined.contains("uuid"), "the UUID rule speaks: {joined}");
    assert!(
        joined.contains("ingot"),
        "the emit-coverage rule speaks: {joined}"
    );
}

/// The path-stripping rule's planted control (§3.7): an artifact whose
/// bytes embed its checkout path — the compile's path surface leaked —
/// must be flagged, even when the two artifacts are otherwise identical.
#[test]
fn the_planted_path_leak_is_caught() {
    let planted = planted_path_leak();
    let ReleaseIdentity::Diverged(findings) = planted else {
        panic!("a checkout-path leak must not read as identical");
    };
    let joined = findings.join("\n");
    assert!(
        joined.contains("path"),
        "the path-stripping rule speaks: {joined}"
    );
}

/// A leaked path in only one of the two artifacts is still caught: the
/// rule scans each artifact against its own checkout, not against the
/// other one.
#[test]
fn a_one_sided_path_leak_is_caught_too() {
    let checkout_a = Path::new("/work/alpha");
    let checkout_b = Path::new("/work/beta");
    let leak_marker = b"/work/alpha".to_vec();
    let mut leaked = vec![9_u8; 64];
    leaked[..leak_marker.len()].copy_from_slice(&leak_marker);
    let first = ReleaseFacts {
        bytes: leaked,
        uuid: [7_u8; 32],
        ingot_count: 1,
    };
    let second = ReleaseFacts {
        bytes: vec![9_u8; 64],
        uuid: [7_u8; 32],
        ingot_count: 1,
    };
    let ReleaseIdentity::Diverged(findings) =
        compare_release_artifacts(&first, &second, checkout_a, checkout_b)
    else {
        panic!("a one-sided leak must not read as identical");
    };
    assert!(
        findings.join("\n").contains("path"),
        "the path rule names the leaked side: {findings:?}"
    );
}

/// The gate verdict's shape: a clean audit with green rows is green; a
/// red row names its stage and command — the same verdict core g2/g3
/// run through.
#[test]
fn the_verdict_holds_the_gate_shape() {
    let audit = audit_g4_stages(&G4_STAGES);
    let rows = G4_STAGES
        .iter()
        .map(|stage| StageRow {
            id: stage.id,
            command: stage.command.to_owned(),
            passed: true,
            duration_us: 1,
        })
        .collect::<Vec<_>>();
    assert!(gate_verdict(&audit, &rows).is_ok(), "green is green");

    let mut red = rows;
    red[1].passed = false;
    let failures = gate_verdict(&audit, &red).expect_err("a red row is a red gate");
    assert!(
        failures.iter().any(|line| line.contains("normalization")),
        "the failing stage is named: {failures:?}"
    );
}
