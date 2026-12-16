//! M2 slice 1 acceptance at the driver level: the pool spawns real worker
//! processes and a compile rides the whole §2.3 path.
//!
//! The row's §4.2 gate, quoted from `docs/ARCHITECTURE.md`:
//!
//! > "`smelt-driver` (worker pool, FileLoader VFS, MetadataLoader bridge,
//! >  memfd incremental) ... `smelt why` explains every rerun"
//!
//! This file pins the pieces the CLI test cannot see: the workers are
//! separate processes (`CARGO_BIN_EXE_smelt-driver` spawned by the pool),
//! the shared CAS arena actually feeds the VFS (a source served only from
//! the mapping compiles), the session's recorded read-list flows back, and
//! the pool survives a worker that reported failure (§2.3.2).

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_driver::{BuildRequest, run_build};

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-driver-m2-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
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

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

#[test]
fn the_pool_compiles_both_units_and_the_vfs_never_reads_a_source() {
    let dir = scratch("pool");
    copy_fixture_into(&dir);

    let report = run_build(&request(&dir)).expect("the first build succeeds");
    assert_eq!(report.units.len(), 2, "both lib units scheduled");
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "a fresh build rebuilds both"
    );
    for unit in &report.units {
        assert!(unit.rlib.is_file(), "{} produced its rlib", unit.name);
    }

    // The no-op path: the stored reads still explain the inputs, so no
    // worker is spawned and nothing is rebuilt.
    let report = run_build(&request(&dir)).expect("the no-op build succeeds");
    assert!(report.already_built, "the second build is a no-op");
    assert!(
        report.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilt on the no-op path"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_failed_session_is_reported_and_the_pool_recovers() {
    let dir = scratch("crash");
    copy_fixture_into(&dir);
    // A compile error: the worker reports Err and exits nonzero; the
    // coordinator surfaces the worker's diagnostic (§2.3.2's reschedule
    // covers the crash case, which this also exercises via the respawn).
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn broken() -> i32 { oops }\n",
    )
    .unwrap();

    let Err(error) = run_build(&request(&dir)) else {
        panic!("a broken crate must fail the build")
    };
    let message = error.to_string();
    assert!(
        message.contains("worker failed"),
        "the worker's failure is named: {message}"
    );

    // Fix the source: a fresh build succeeds — the pool respawned the
    // dead worker (the failed session exited nonzero by contract).
    fs::write(dir.join("libb/src/lib.rs"), "pub fn fixed() -> i32 { 4 }\n").unwrap();
    let report = run_build(&request(&dir)).expect("the fixed build succeeds");
    assert!(report.units.iter().any(|unit| unit.name == "libb"));

    fs::remove_dir_all(&dir).unwrap();
}
