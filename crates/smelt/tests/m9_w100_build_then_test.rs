//! W100 acceptance: `smelt build` then `smelt test` on the same checkout.
//!
//! A reused covered unit's artifact of record is its ingot-link table and
//! the restored rlib carries no object code, so the harness link that
//! `smelt test` runs needs the stock re-invocation even when the reuse
//! gate closed the build — the stock-demand flip must run on the no-op
//! path too, not only when the scheduler stalls.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`).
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

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w100-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn copy_fixture_into(dir: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_dir(&fixture, &dir.join("two_crate"));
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

#[test]
fn a_build_then_a_test_links_the_harness_binary() {
    let dir = scratch("build-then-test");
    copy_fixture_into(&dir);
    let project = dir.join("two_crate");
    let (_, build_err, build_code) = run_at(&project, &["build"]);
    assert_eq!(build_code, Some(0), "smelt build failed: {build_err}");
    let (test_out, test_err, test_code) = run_at(&project, &["test"]);
    assert_eq!(
        test_code,
        Some(0),
        "smelt test after a build links the harness binary: {test_err}\n{test_out}"
    );
    assert!(
        test_out.contains("selection: "),
        "the test report is the normal one: {test_out}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_second_build_after_a_test_stays_a_no_op() {
    let dir = scratch("test-then-build");
    copy_fixture_into(&dir);
    let project = dir.join("two_crate");
    let (_, err, code) = run_at(&project, &["test"]);
    assert_eq!(code, Some(0), "the first test run failed: {err}");
    let (out, err, code) = run_at(&project, &["build"]);
    assert_eq!(code, Some(0), "the follow-up build failed: {err}");
    assert!(
        out.contains("already built") || out.contains("[reused]"),
        "the build answers from the store: {out}"
    );
    let _ = fs::remove_dir_all(&dir);
}
