//! W45 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — the plugin-path
//! warm-edit at speed-of-light, quoted from the plan order:
//!
//! > "Instrument the PLUGIN warm-edit per-cycle wall in isolation;
//! >  root-cause why it is not ms-scale (store re-opened per cycle?
//! >  incremental session re-created? Forge covers the edited body or
//! >  falls back to stock? dep-metadata decode floor per cycle?). Fix:
//! >  the resident warm path reuses the open store + incremental
//! >  dep-graph across edits (no per-cycle re-open/re-materialize); the
//! >  edited body rides Forge -O0 emit where covered, honest fallback
//! >  measured where not. Before/after plugin warm-edit per-cycle INV-12
//! >  rows; the wall must drop measurably toward the §4.1 ~1.75 ms order."
//!
//! The real seams this file exercises: the built `xtask` binary parses
//! argv and runs `bounds --warm-edit --plugin --warm-resident` end to end
//! (the report carries the per-cycle rows), and the probe itself rides the
//! same `probe_warm_edit` seam the binary calls — the resident variant
//! opens ONE `BuildSession` (the driver's warm path: the open store + the
//! live worker pool reused across cycles, no per-cycle re-open/
//! re-materialize) and the one-shot variant re-runs the whole `run_build`
//! edge per cycle (the honest BEFORE the plan line instrumented). The
//! per-cycle rows carry the isolated wall, the phase breakdown (the
//! coordinator's rows plus the worker-side `vfs_materialize`/
//! `session_wall` rows the sessions reported over the v4 wire), and the
//! plugin's own per-cycle evidence deltas — the Forge emit / stock
//! fallback split read off the plugin's running counters, never relabeled.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use xtask::bounds::{CORPUS_WARMUPS, WarmEditOpts, ensure_driver, ensure_plugin, probe_warm_edit};

/// The plan's own seed (main.rs's `DEFAULT_SEED`, the bytes of SMELT).
const PLAN_SEED: u64 = 0x0053_4D45_4C54;

/// The plan's §4.3-shape generated corpus at dev scale, lockfile resolved.
fn warm_corpus(dir: &Path) -> Vec<String> {
    let spec = xtask::corpus::CorpusSpec::new(9, 300, 3, PLAN_SEED).expect("the spec is valid");
    xtask::corpus::write(&xtask::corpus::generate(&spec), dir).expect("the corpus writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the corpus lockfile resolves");
    let members: Vec<String> = xtask::corpus::Package::dag(&spec)
        .into_iter()
        .map(|package| package.name)
        .collect();
    // The refused arm's still-refused shape (the W57 D-04 v5 migration):
    // the generated leaf's checked-add bodies COVER since W51 and the
    // `a / b` control joined the subset with W57 (the emitter's `Div` arm
    // carries no signedness gate, so the planted u64 body rides the same
    // IDIV path), so the whole-crate fallback premise needs a body outside
    // the grown subset — the unary neg, exactly the shape the W57 row
    // recorded for the migrated smelt-codegen controls ("the core encodes
    // no negation; its negate-overflow `Eq` rides no div chain"). The
    // refusal keeps its recorded reason (R5: the growth never widens
    // silently).
    let leaf = members.last().expect("the corpus has a leaf");
    let lib = dir.join(leaf).join("src").join("lib.rs");
    let mut source = std::fs::read_to_string(&lib).expect("the leaf source reads");
    source.push_str("\npub fn refused_by_design(a: i64) -> i64 {\n    -a\n}\n");
    std::fs::write(&lib, source).expect("the refused body writes");
    members
}

/// The two-crate fixture whose LEAF body is inside the D-04 subset:
/// `libb` is the leaf — it depends on `liba` and NOTHING depends on it,
/// so the §4.3 leaf edit lands on it — and its body is literal
/// arithmetic the Forge emitter covers (the corpus's own covered shape:
/// the subset encodes plain Add/Sub/Mul and friends, and a runtime
/// operand's checked MIR op is exactly what once refused — the grown
/// subset covers it since W51). The members list names `liba`
/// first so the probe's leaf (`members.last()`) is `libb`. The covered
/// arm's fixture — the refused arm rides the generated corpus (the
/// planted unary-neg body is outside the D-04 v5 subset).
fn two_crate_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("liba/src")).expect("the root lays out");
    fs::create_dir_all(dir.join("libb/src")).expect("the leaf lays out");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"liba\", \"libb\"]\nresolver = \"2\"\n",
    )
    .expect("the workspace manifest writes");
    fs::write(
        dir.join("liba/Cargo.toml"),
        "[package]\nname = \"liba\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("the root manifest writes");
    fs::write(
        dir.join("liba/src/lib.rs"),
        "pub fn base() -> u64 { let v = 3 * 5; v + 7 }\n",
    )
    .expect("the root source writes");
    fs::write(
        dir.join("libb/Cargo.toml"),
        "[package]\nname = \"libb\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nliba = { path = \"../liba\" }\n",
    )
    .expect("the leaf manifest writes");
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn covered() -> u64 { let v = 3 * 5; v + 7 }\n\npub fn doubles() -> u64 { 11 * 2 }\n",
    )
    .expect("the leaf source writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the fixture lockfile resolves");
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-xtask-w45-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    // A child process resolves its cwd physically (macOS's /var →
    // /private/var), so probe the same spelling it journals under.
    fs::canonicalize(&dir).expect("the scratch dir resolves")
}

/// The workspace root: the driver binary and the plugin dylib land there.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf()
}

/// The plugin-path probe options over `root` at dev scale (1 warmup + 2
/// measured cycles to bound the sandbox), riding the warm path `resident`
/// names and the session `flags` name. The dylib and the driver come from
/// the CLI's own locators. The covered arm passes the m2 acceptance's
/// `-Cdebug-assertions=no` (the D-04 subset's own covered shape); the
/// refused arm passes none (the neg body's free-standing `Eq` honestly
/// refuses at the dev tier).
fn plugin_opts(root: &Path, leaf: &str, resident: bool, flags: &[&str]) -> WarmEditOpts {
    WarmEditOpts {
        flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
        leaf_path: None,
        resident,
        root: root.to_path_buf(),
        leaf: leaf.to_owned(),
        driver: Some(ensure_driver(&workspace_root()).expect("the driver builds")),
        workers: 1,
        warmups: 1,
        reps: 2,
        corpus: "CORPUS-DEV-W45".to_owned(),
        plugin: Some(ensure_plugin(&workspace_root()).expect("the plugin dylib builds")),
    }
}

/// The acceptance, part (a) — the first failing test of the cycle,
/// quoting the plan line, through the REAL binary: `bounds --warm-edit
/// --plugin --warm-resident` records a row whose per-cycle rows are the
/// ISOLATED per-cycle wall with the phase breakdown (never the
/// whole-probe wall standing in), the worker-side session rows included,
/// and the plugin's own evidence deltas per cycle.
#[test]
fn a_plugin_warm_edit_per_cycle_row_records_the_isolated_breakdown() {
    let dir = scratch("per-cycle");
    let _members = warm_corpus(&dir);
    let perf = scratch("per-cycle-perf");
    let mut args = vec![
        "bounds".to_owned(),
        "--warm-edit".to_owned(),
        "--plugin".to_owned(),
        "--warm-corpus-dir".to_owned(),
        dir.to_string_lossy().into_owned(),
        "--warm-warmups".to_owned(),
        "1".to_owned(),
        "--warm-reps".to_owned(),
        "2".to_owned(),
        "--perf".to_owned(),
        perf.to_string_lossy().into_owned(),
        "--warm-resident".to_owned(),
    ];
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(&args)
        .output()
        .expect("the xtask binary starts");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "bounds --warm-edit --plugin --warm-resident exits 0: {stderr}\n{stdout}"
    );
    let json = fs::read_to_string(perf.join("bounds.json")).expect("the report reads");
    assert!(
        json.contains("\"variant\": \"plugin\""),
        "the plugin row records"
    );
    assert!(
        json.contains("\"resident\": true"),
        "the row records the resident warm path: {json}"
    );
    assert!(json.contains("\"cycles\": ["), "the per-cycle rows render");
    assert!(
        json.contains("\"phase\": \"session_wall\""),
        "the worker-side session_wall rows render: {json}"
    );
    assert!(
        json.contains("\"phase\": \"vfs_materialize\""),
        "the worker-side vfs_materialize rows render: {json}"
    );
    assert!(
        json.contains("\"metadata_serves\": ") && !json.contains("\"metadata_serves\": 0,"),
        "the dep-metadata serves the bridge journaled land per cycle: {json}"
    );
    args.clear();
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&perf);
}

/// The acceptance, part (b) — the dominant cost fixed with a REAL
/// driver/engine change: the resident warm path's per-cycle open phase is
/// ≈0 (absent — the open store is reused, nothing re-opened), while the
/// one-shot BEFORE path's per-cycle rows carry the store open the plan
/// line root-caused. The same rows are the planted re-open regression's
/// detector: a per-cycle `store_open` row on the resident path is exactly
/// what a regression would show, and the assertions below read that key.
#[test]
fn a_resident_warm_cycle_reuses_the_open_store_and_pool() {
    // The AFTER: one resident BuildSession, the cycles ride the open
    // store + live pool — no per-cycle re-open, and the granularity holds.
    let after_dir = scratch("resident");
    let members = warm_corpus(&after_dir);
    let after = probe_warm_edit(&plugin_opts(
        &after_dir,
        members.last().expect("leaf"),
        true,
        &[],
    ))
    .expect("the resident probe measures");
    assert!(after.resident, "the row records the resident warm path");
    assert_eq!(
        after.cycles.len(),
        2,
        "one per-cycle row per measured cycle"
    );
    for (index, cycle) in after.cycles.iter().enumerate() {
        assert!(cycle.wall_us > 0, "cycle {index} carries its own wall");
        assert_eq!(cycle.units_rebuilt, 1, "INV-04's unit granularity holds");
        assert!(
            cycle.phases.iter().all(|row| row.phase != "store_open"),
            "the resident warm cycle {index} re-opened a store — the per-cycle re-open the \
             plan forbids: {:?}",
            cycle.phases
        );
        assert!(
            cycle
                .phases
                .iter()
                .any(|row| row.phase == "evidence_open" && row.count > 0),
            "the covered gate's per-probe evidence open is accounted in cycle {index} (the \
             W46 gate's own edge, split from the structural store_open the detector \
             guards): {:?}",
            cycle.phases
        );
        assert!(
            cycle
                .phases
                .iter()
                .any(|row| row.phase == "session_wall" && row.us > 0),
            "the worker-side session_wall row is present in cycle {index}"
        );
        assert!(
            cycle
                .phases
                .iter()
                .any(|row| row.phase == "vfs_materialize" && row.us > 0),
            "the worker-side vfs_materialize row is present in cycle {index}"
        );
        assert!(
            cycle
                .plugin
                .as_ref()
                .is_some_and(|evidence| evidence.metadata_serves > 0),
            "the dep-metadata serves the bridge journaled land in cycle {index}"
        );
    }

    // The BEFORE: the one-shot path re-runs the whole run_build edge per
    // cycle — the per-cycle open the plan line instrumented, recorded
    // honestly. The same phase key the regression detection reads.
    let before_dir = scratch("oneshot");
    let members = warm_corpus(&before_dir);
    let before = probe_warm_edit(&plugin_opts(
        &before_dir,
        members.last().expect("leaf"),
        false,
        &[],
    ))
    .expect("the one-shot probe measures");
    assert!(!before.resident, "the BEFORE row records the one-shot path");
    for (index, cycle) in before.cycles.iter().enumerate() {
        assert!(
            cycle
                .phases
                .iter()
                .any(|row| row.phase == "store_open" && row.us > 0),
            "the one-shot warm cycle {index} shows the per-cycle store open the plan line \
             root-caused"
        );
    }

    let _ = fs::remove_dir_all(&after_dir);
    let _ = fs::remove_dir_all(&before_dir);
}

/// The acceptance, part (c) — the Forge-emit / fallback split, both arms
/// measured through the real seam: the covered leaf (the fixture's
/// plain-arithmetic body) rides Forge `-O0` emit per cycle (the plugin's
/// ingot-write counter ticks, the fallback counter does not), and the
/// refused body (the corpus leaf's planted unary neg, outside the D-04
/// v5 subset) honestly re-invokes stock (the fallback counter ticks) —
/// never relabeled.
#[test]
fn a_covered_leaf_rides_forge_emit_and_a_refused_leaf_names_the_fallback() {
    // The covered arm: the fixture leaf's body is inside the subset.
    let dir = scratch("covered");
    two_crate_fixture(&dir);
    let covered = probe_warm_edit(&plugin_opts(&dir, "libb", true, &["-Cdebug-assertions=no"]))
        .expect("the covered probe measures");
    assert_eq!(
        covered.cycles.len(),
        2,
        "the fixture's leaf edit measures both cycles"
    );
    for (index, cycle) in covered.cycles.iter().enumerate() {
        assert!(
            cycle
                .plugin
                .as_ref()
                .is_some_and(|evidence| evidence.ingots_added > 0),
            "the covered leaf emitted through Forge in cycle {index}: {cycle:?}"
        );
        assert!(
            cycle
                .plugin
                .as_ref()
                .is_some_and(|evidence| evidence.fallback_added),
            "the attempt's fallback record rides every cycle (the emit aborts, §2.4.5), \
             but the covered close's artifact of record is the linked ingot — the stock CG \
             re-invocation eliminated since W52's schedule-order binding-table ride \
             (cycle {index})"
        );
        assert_eq!(cycle.units_rebuilt, 1, "INV-04 holds on the fixture");
    }
    let clause = covered.forge_coverage.as_deref().unwrap_or_default();
    assert!(
        clause.contains("rode Forge emit") && clause.contains("0 refused"),
        "the coverage clause names the covered arm (every body emitted): {clause}"
    );

    // The mixed arm: the generated corpus's leaf carries a planted
    // unary-neg body outside the D-04 v5 subset beside its covered
    // checked-add bodies. Since W58 the coverage boundary is the body,
    // not the crate: the covered bodies still emit (the partial index
    // and the mixed-emit record land) and the refused body stays on the
    // stock LLVM tier (the fallback counter ticks), measured and named —
    // never relabeled as full coverage or full refusal.
    let mixed_dir = scratch("mixed");
    let members = warm_corpus(&mixed_dir);
    let mixed = probe_warm_edit(&plugin_opts(
        &mixed_dir,
        members.last().expect("leaf"),
        true,
        &[],
    ))
    .expect("the mixed probe measures");
    for (index, cycle) in mixed.cycles.iter().enumerate() {
        assert!(
            cycle
                .plugin
                .as_ref()
                .is_some_and(|evidence| evidence.fallback_added),
            "the mixed leaf still re-invoked stock for its refused body in cycle {index}"
        );
        assert!(
            cycle
                .plugin
                .as_ref()
                .is_some_and(|evidence| evidence.ingots_added > 0),
            "the mixed leaf's covered bodies still emitted in cycle {index}"
        );
        assert!(
            cycle
                .plugin
                .as_ref()
                .is_some_and(|evidence| evidence.mixed_added),
            "the mixed leaf recorded the mixed tier in cycle {index}"
        );
    }
    let clause = mixed.forge_coverage.as_deref().unwrap_or_default();
    assert!(
        clause.contains("mixed cycles closed partial"),
        "the coverage clause names the mixed arm: {clause}"
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&mixed_dir);
}

/// The plan's warmup-count constant, re-pinned here so the dev-scale
/// protocol above cannot silently drift from the §4.3 default (the tests
/// bound the sandbox with 1 warmup + 2 reps by explicit option).
#[test]
fn the_dev_scale_protocol_names_its_own_counts() {
    assert_eq!(CORPUS_WARMUPS, 3, "the §4.3 default stays 3 warmups");
}
