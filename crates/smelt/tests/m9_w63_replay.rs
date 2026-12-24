//! W63 acceptance: `smelt replay`, the explainable replay of a recorded
//! build.
//!
//! The two-crate fixture is copied to a scratch workspace and built once
//! through the real `smelt` binary; `smelt replay` then re-executes the
//! build from the recorded reads and reports every unit matched, exiting
//! 0. A planted source edit must surface as a divergence on the named
//! unit with a non-zero exit, and a missing records store must make the
//! command refuse honestly.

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

use smelt::json::{JsonValue, SCHEMA_TEXT, Schema};

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w63-replay-{name}-{}", std::process::id()));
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

#[test]
fn replay_matches_a_recorded_build_and_exits_zero() {
    let dir = scratch("matched");
    copy_fixture_into(&dir);
    let (_, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "build failed: {stderr}");

    let (stdout, stderr, code) = run_at(&dir, &["replay"]);
    assert_eq!(code, Some(0), "replay failed: {stderr}");
    assert!(stdout.contains("smelt replay"), "{stdout}");
    assert!(stdout.contains("liba"), "{stdout}");
    assert!(stdout.contains("libb"), "{stdout}");
    assert!(stdout.contains("matched"), "{stdout}");
    assert!(
        stdout.contains("2 matched, 0 diverged, 0 skipped"),
        "every unit matched: {stdout}"
    );

    // The same receipt through the schema'd `--json` surface.
    let (stdout, stderr, code) = run_at(&dir, &["replay", "--json"]);
    assert_eq!(code, Some(0), "replay --json failed: {stderr}");
    let value = JsonValue::parse(stdout.trim_end()).expect("stdout parses as one object");
    let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");
    schema
        .validate(&value, "replay")
        .unwrap_or_else(|error| panic!("replay object validates against cli.v1: {error}"));
    assert_eq!(
        value.get("diverged").and_then(JsonValue::as_bool),
        Some(false)
    );
    let units = value
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units is an array");
    assert_eq!(units.len(), 2);
    for unit in units {
        assert_eq!(
            unit.get("status").and_then(JsonValue::as_str),
            Some("matched")
        );
        assert_eq!(
            unit.get("replayed").and_then(JsonValue::as_bool),
            Some(true)
        );
    }

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_source_edit_diverges_the_named_unit_and_exits_non_zero() {
    let dir = scratch("diverged");
    copy_fixture_into(&dir);
    let (_, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "build failed: {stderr}");

    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 5\n}\n",
    )
    .unwrap();

    let (stdout, stderr, code) = run_at(&dir, &["replay"]);
    assert_eq!(code, Some(1), "a divergence exits non-zero: {stderr}");
    let libb_line = stdout
        .lines()
        .find(|line| line.contains("libb"))
        .unwrap_or_else(|| panic!("libb named in the receipt: {stdout}"));
    assert!(libb_line.contains("diverged"), "{libb_line}");
    assert!(
        libb_line.contains("output") || libb_line.contains("recorded reads changed"),
        "the divergence carries a reason: {libb_line}"
    );
    assert!(stdout.contains("1 diverged"), "{stdout}");

    // The replay committed the rebuilt generation; a second edit diverges
    // again, and the JSON receipt says the same thing: diverged true.
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 7\n}\n",
    )
    .unwrap();
    let (stdout, stderr, code) = run_at(&dir, &["replay", "--json"]);
    assert_eq!(code, Some(1), "json divergence exits non-zero: {stderr}");
    let value = JsonValue::parse(stdout.trim_end()).expect("stdout parses as one object");
    assert_eq!(
        value.get("diverged").and_then(JsonValue::as_bool),
        Some(true)
    );
    let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");
    schema
        .validate(&value, "replay")
        .unwrap_or_else(|error| panic!("replay object validates against cli.v1: {error}"));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_missing_records_store_refuses_honestly() {
    let dir = scratch("missing-store");
    copy_fixture_into(&dir);
    let (_, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "build failed: {stderr}");
    fs::remove_dir_all(dir.join("target/smelt")).unwrap();

    let (stdout, stderr, code) = run_at(&dir, &["replay"]);
    assert_ne!(code, Some(0), "replay refuses without a record: {stdout}");
    assert!(
        stderr.contains("no recorded build to replay"),
        "the refusal is explicit: {stderr}"
    );

    fs::remove_dir_all(&dir).unwrap();
}
