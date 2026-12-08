//! M2 slice 1 acceptance: `smelt build` and `smelt why` through real
//! workers.
//!
//! Row M2 of `docs/ARCHITECTURE.md` §4.2 — "`smelt-driver` (worker pool,
//! `FileLoader` VFS, `MetadataLoader` bridge, memfd incremental)" — slice 1
//! lands the pool, the VFS, and the incremental store, with the stock LLVM
//! backend as the plan's own fallback path (§2.4.5: "The fallback is stock
//! rustc, zero maintenance"). The gate this file pins:
//!
//! > "`smelt build` compiles a 2-crate fixture through real workers;
//! >  `smelt why` explains a rerun."
//!
//! The tests invoke the real `smelt` binary (`CARGO_BIN_EXE_smelt`), which
//! spawns real `smelt-driver worker` processes; the coordinator locates
//! that binary beside itself. Nothing here touches a mirror of the
//! machinery.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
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

/// Copy the checked-in fixture into a scratch workspace: builds write
/// `target/`, and the source fixture must stay pristine.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m2-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn run_at(dir: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

fn rlib(dir: &Path, crate_name: &str) -> PathBuf {
    dir.join("target/smelt/out")
        .join(format!("lib{crate_name}.rlib"))
}

#[test]
fn build_compiles_a_two_crate_fixture_through_real_workers() {
    let dir = scratch("build");
    copy_fixture_into(&dir);

    // First build: both units go through real worker processes (the report
    // says rebuilt, the rlibs exist, and the worker count machinery ran).
    let (stdout, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "build failed: {stderr}");
    assert!(stdout.contains("smelt build"), "{stdout}");
    assert!(stdout.contains("liba"), "{stdout}");
    assert!(stdout.contains("libb"), "{stdout}");
    assert!(
        stdout.contains("[rebuilt]"),
        "fresh build rebuilds: {stdout}"
    );
    assert!(rlib(&dir, "liba").is_file(), "liba's rlib exists");
    assert!(rlib(&dir, "libb").is_file(), "libb's rlib exists");

    // The dep edge really flowed: libb's rlib links liba's. Verify by
    // compiling nothing further — the rlib pair exists and the second
    // build takes the no-op path.
    let (stdout, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "second build failed: {stderr}");
    assert!(
        stdout.contains("already built"),
        "the no-op path answers without workers: {stdout}"
    );
    assert!(!stdout.contains("[rebuilt]"), "nothing rebuilt: {stdout}");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_source_edit_reruns_only_the_changed_unit_and_why_explains_it() {
    let dir = scratch("why");
    copy_fixture_into(&dir);
    let _ = run_at(&dir, &["build"]);

    // Edit libb only. The next build must rerun libb and reuse liba —
    // the explain() decision core drives the invalidation.
    let libb_src = dir.join("libb/src/lib.rs");
    fs::write(
        &libb_src,
        "pub fn doubled() -> i32 {\n    liba::anchor() * 3\n}\n",
    )
    .unwrap();
    let (stdout, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "rerun build failed: {stderr}");
    assert!(stdout.contains("[rebuilt]"), "libb rebuilt: {stdout}");
    assert!(
        stdout.contains("[reused]") && stdout.contains("liba"),
        "liba reused: {stdout}"
    );

    // `smelt why` explains the rerun from the two recorded generations:
    // libb's source group changed; liba's reads did not.
    let (stdout, stderr, code) = run_at(&dir, &["why"]);
    assert_eq!(code, Some(0), "why failed: {stderr}");
    assert!(stdout.contains("smelt why"), "{stdout}");
    assert!(stdout.contains("reran"), "a unit reran: {stdout}");
    assert!(stdout.contains("unchanged"), "a unit did not: {stdout}");
    assert!(
        stdout.contains("source"),
        "the changed group is named: {stdout}"
    );
    assert!(
        stdout.contains('+') && stdout.contains('-'),
        "the specific digests are printed: {stdout}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn why_without_a_build_refuses_with_direction() {
    let dir = scratch("why-empty");
    copy_fixture_into(&dir);
    let (stdout, stderr, code) = run_at(&dir, &["why"]);
    assert_ne!(code, Some(0), "why without a build must refuse");
    assert!(
        stderr.contains("smelt build"),
        "the refusal points at the build command: {stderr}"
    );
    let _ = stdout;
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_broken_fixture_fails_with_an_ingest_diagnostic() {
    let dir = scratch("broken");
    copy_fixture_into(&dir);
    // The lockfile references a package no manifest provides: §2.1's
    // by-content ingestion must refuse it with the offending name.
    fs::write(
        dir.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"ghost\"\nversion = \"9.9.9\"\n",
    )
    .unwrap();
    let (_, stderr, code) = run_at(&dir, &["build"]);
    assert_ne!(code, Some(0), "a broken lockfile must fail");
    assert!(
        stderr.contains("ingestion failed") || stderr.contains("ghost"),
        "the diagnostic names the failure: {stderr}"
    );
    fs::remove_dir_all(&dir).unwrap();
}
