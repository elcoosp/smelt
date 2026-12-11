//! M1 acceptance — the build-script execution half (§3.2, W32).
//!
//! The plan line this test pins (§3.2 of `docs/ARCHITECTURE.md`):
//!
//! > "Run sandboxed; the files/env they declare (`cargo:rerun-if-changed`,
//! >  `cargo:rerun-if-env-changed`) are keyed. Outputs cached by content.
//! >  The script's `OUT_DIR` contents join the key of the crate that reads
//! >  them."
//!
//! The fixture (`fixtures/m7_build_script`) is a workspace whose `genreader`
//! crate carries a `build.rs` that writes a constant `gen.rs` and a
//! `stamp.txt` echoing the declared `input.txt`, then prints
//! `cargo:rerun-if-changed=input.txt`. The driver compiles that script with
//! real `rustc`, spawns it as a real sandboxed process, keys the run through
//! `smelt_cas::drive_rerun`, stores the `OUT_DIR` in the CAS, and joins the
//! `OUT_DIR` digest into the reader's key through the `Source` group. The
//! spawned processes are real (INV-07): the build script is a compiled host
//! binary the driver executes, and the reader is compiled by a real worker.
//!
//! What this test asserts is the build-script half itself — the spawned
//! script's rerun/reuse decision (the §3.2 "keyed" + "cached by content"
//! clauses), the `OUT_DIR` digest's movement on a declared-input edit (the
//! "`OUT_DIR` contents join the reader's key" clause), the reader's reuse on a
//! no-change build, and the `drive_rerun` oracle's INV-01 control. The
//! reader's reuse rides the same `reuse_is_clean` gate as every lib unit; the
//! warm-edit fold-transient fix in this PR (read-list keying, INV-01) makes
//! that gate hold, so the reader's no-op reuse is asserted, not tolerated.

#![feature(rustc_private)]

use std::fs;
use std::path::{Path, PathBuf};

use smelt_cas::RerunViolation;
use smelt_driver::{BuildRequest, run_build};

/// The fixture, copied to a scratch dir so the test's edits do not mutate the
/// source tree.
fn scratch_fixture() -> PathBuf {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/m7_build_script");
    let dir = std::env::temp_dir().join(format!(
        "smelt-m7-build-script-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    copy_recursive(&fixture, &dir);
    dir
}

/// A recursive copy that preserves file contents (the fixture's `input.txt`
/// and `build.rs` are bytes the test edits).
fn copy_recursive(src: &Path, dst: &Path) {
    if src.is_dir() {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            copy_recursive(&entry.path(), &dst.join(entry.file_name()));
        }
    } else {
        fs::copy(src, dst).unwrap();
    }
}

/// A build request over the scratch dir with the cargo-built driver binary.
fn request(root: &Path) -> BuildRequest {
    BuildRequest {
        root: root.to_path_buf(),
        workers: 1,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
    }
}

/// The build-script line for `package`, or panic.
fn script_for<'a>(
    report: &'a smelt_driver::BuildReport,
    package: &str,
) -> &'a smelt_driver::BuildScriptLine {
    report
        .build_scripts
        .iter()
        .find(|line| line.package == package)
        .unwrap_or_else(|| panic!("the report carries the build script for `{package}`"))
}

/// The unit outcome for `package`, or panic.
fn unit_for<'a>(
    report: &'a smelt_driver::BuildReport,
    package: &str,
) -> &'a smelt_driver::UnitOutcome {
    report
        .units
        .iter()
        .find(|unit| unit.package == package)
        .unwrap_or_else(|| panic!("the report carries the unit for `{package}`"))
}

#[test]
fn a_build_script_runs_and_joins_its_out_dir_into_the_reader() {
    let root = scratch_fixture();

    // (1) Cold build: the script is compiled by real rustc and spawned; the
    // reader compiles against the generated `gen.rs`; the OUT_DIR digest
    // joins the reader's key (the reader key differs from a content-only
    // one); the drive_rerun oracle is clean.
    let first = run_build(&request(&root)).expect("the first build succeeds");
    let script = script_for(&first, "genreader");
    assert!(script.reran, "the build script spawns on the cold build");
    assert!(
        script.violations.is_empty(),
        "the honest run has no drive_rerun violations: {:?}",
        script.violations
    );
    let reader = unit_for(&first, "genreader");
    assert!(reader.rebuilt, "the reader rebuilds on the cold build");
    // The join moved the reader key off a content-only one: the OUT_DIR
    // digest is folded in (§3.2).
    assert_ne!(
        script.reader_key,
        smelt_cas::Key::of(b"genreader unit"),
        "the OUT_DIR join folds into the reader key"
    );
    let cold_digest = script.out_dir_digest;

    // (2) No change: the script is NOT re-spawned (the §3.2 "cached by
    // content" + "keyed" clauses — drive_rerun's cache hit reuses the prior
    // OUT_DIR from the CAS without spawning), the OUT_DIR digest is stable,
    // and the reader reuses (its read-list is clean and its rlib is on disk).
    let second = run_build(&request(&root)).expect("the second build succeeds");
    let script = script_for(&second, "genreader");
    assert!(
        !script.reran,
        "the build script does not re-spawn when its declared inputs are unchanged"
    );
    assert_eq!(
        script.out_dir_digest, cold_digest,
        "the OUT_DIR digest is stable when nothing changed"
    );
    let reader = unit_for(&second, "genreader");
    assert!(
        !reader.rebuilt,
        "the reader reuses when the OUT_DIR digest is unchanged"
    );

    // (3) Edit the declared input: the script re-runs (input.txt declared),
    // the OUT_DIR digest moves (stamp.txt echoes input.txt), and the reader
    // rebuilds through the join — the read-list change a moved digest forces.
    // gen.rs is byte-identical across this edit, so the rebuild is the join's
    // load-bearing effect, not a generated-source change.
    let input = root.join("genreader/input.txt");
    fs::write(
        &input,
        "a changed declared input moves the OUT_DIR digest\n",
    )
    .unwrap();
    let third = run_build(&request(&root)).expect("the third build succeeds");
    let script = script_for(&third, "genreader");
    assert!(
        script.reran,
        "the build script re-spawns when a declared input changes"
    );
    assert_ne!(
        script.out_dir_digest, cold_digest,
        "the OUT_DIR digest moves when a declared input changes"
    );
    let reader = unit_for(&third, "genreader");
    assert!(
        reader.rebuilt,
        "the reader rebuilds when the OUT_DIR digest moves (the join is load-bearing: gen.rs is constant)"
    );

    // (4) Edit a non-declared file: the script does not re-spawn (only
    // `input.txt` is declared), the OUT_DIR digest is stable, and the reader
    // reuses (no declared input moved, no generated byte moved).
    fs::write(root.join("genreader/note.txt"), "an undeclared edit").unwrap();
    let fourth = run_build(&request(&root)).expect("the fourth build succeeds");
    let script = script_for(&fourth, "genreader");
    assert!(
        !script.reran,
        "the build script does not re-spawn for an undeclared edit"
    );
    assert_eq!(
        script.out_dir_digest,
        script_for(&third, "genreader").out_dir_digest,
        "the OUT_DIR digest is stable for an undeclared edit"
    );
    let reader = unit_for(&fourth, "genreader");
    assert!(
        !reader.rebuilt,
        "the reader does not rebuild for an undeclared edit"
    );

    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_unjoined_out_dir_plant_is_the_stale_output_detector() {
    // INV-01 (§3.6): a reader keyed without the OUT_DIR join misses an input
    // it reads. The drive_rerun oracle catches it: the planted control re-runs
    // the fixture with the reader keyed content-only and must report
    // `UnjoinedOutDir`. This is the detector the acceptance scenario above
    // relies on — without the join, an `input.txt` edit (constant `gen.rs`)
    // would leave the reader stale, exactly the breach this plant names.
    let report = smelt_cas::planted_unjoined_out_dir();
    assert!(
        report.violations.contains(&RerunViolation::UnjoinedOutDir),
        "the oracle catches a reader keyed without the OUT_DIR join: {:?}",
        report.violations
    );
}
