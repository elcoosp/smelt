//! W75 acceptance: `smelt doctor [--json]`, the read-only environment
//! readiness report, and the shared `--help` command list.
//!
//! In the checked-out repository the pinned toolchain row is ok; in a
//! fresh directory whose records store path does not exist the
//! records-store row warns. Both objects validate against
//! `schema/cli.v1.json`, and `--help` lists both new commands.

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

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the checkout root")
        .to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w75-doctor-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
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

fn parsed_object(stdout: &str) -> JsonValue {
    JsonValue::parse(stdout.trim_end()).expect("stdout parses as one object")
}

fn validate(value: &JsonValue, command: &str) {
    let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");
    schema
        .validate(value, command)
        .unwrap_or_else(|error| panic!("{command} object validates against cli.v1: {error}"));
}

fn row<'a>(value: &'a JsonValue, name: &str) -> &'a JsonValue {
    value
        .get("rows")
        .and_then(JsonValue::as_array)
        .expect("rows is an array")
        .iter()
        .find(|row| row.get("name").and_then(JsonValue::as_str) == Some(name))
        .unwrap_or_else(|| panic!("the report carries a `{name}` row: {value}"))
}

fn row_status(value: &JsonValue, name: &str) -> String {
    row(value, name)
        .get("status")
        .and_then(JsonValue::as_str)
        .expect("the row carries a status")
        .to_owned()
}

#[test]
fn doctor_json_in_a_normal_checkout_reports_the_toolchain_row_ok() {
    let root = repo_root();
    let (stdout, stderr, code) = run_at(&root, &["doctor", "--json"]);
    assert_eq!(
        code,
        Some(0),
        "doctor --json exits 0 in a normal checkout: {stderr}"
    );
    let value = parsed_object(&stdout);
    validate(&value, "doctor");
    assert_eq!(
        value.get("command").and_then(JsonValue::as_str),
        Some("doctor")
    );
    assert_eq!(value.get("ready").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(
        row_status(&value, "toolchain"),
        "ok",
        "the pinned toolchain row is ok: {stdout}"
    );
    for name in [
        "toolchain",
        "rustc-dev",
        "codegen-plugin",
        "records-store",
        "wrap-cache",
    ] {
        let status = row_status(&value, name);
        assert!(
            matches!(status.as_str(), "ok" | "missing" | "warn"),
            "the `{name}` row has a valid status: {status}"
        );
    }
}

#[test]
fn doctor_on_a_missing_store_path_warns() {
    let dir = scratch("fresh");
    let (stdout, stderr, code) = run_at(&dir, &["doctor", "--json"]);
    assert_eq!(
        code,
        Some(0),
        "a missing optional artifact does not fail doctor: {stderr}"
    );
    let value = parsed_object(&stdout);
    validate(&value, "doctor");
    assert_eq!(
        row_status(&value, "records-store"),
        "warn",
        "an absent store path warns: {stdout}"
    );
    assert_eq!(
        row_status(&value, "wrap-cache"),
        "missing",
        "an absent wrap cache is reported missing: {stdout}"
    );

    let (text, stderr, code) = run_at(&dir, &["doctor"]);
    assert_eq!(code, Some(0), "doctor text exits 0: {stderr}");
    assert!(
        text.contains("records-store: warn"),
        "the text report carries the warning row: {text}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn doctor_refuses_malformed_argv_with_exit_two() {
    let dir = scratch("usage");
    let (_, stderr, code) = run_at(&dir, &["doctor", "extra"]);
    assert_eq!(code, Some(2), "doctor extra is a usage error: {stderr}");
    assert!(stderr.contains("error"), "the refusal explains: {stderr}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn help_lists_verify_and_doctor() {
    let dir = scratch("help");
    let (stdout, stderr, code) = run_at(&dir, &["--help"]);
    assert_eq!(code, Some(0), "--help exits 0: {stderr}");
    assert!(
        stdout.contains("verify"),
        "--help lists the verify command: {stdout}"
    );
    assert!(
        stdout.contains("doctor"),
        "--help lists the doctor command: {stdout}"
    );
    fs::remove_dir_all(&dir).unwrap();
}
