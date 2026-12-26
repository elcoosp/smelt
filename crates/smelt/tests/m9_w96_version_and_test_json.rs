//! W96 acceptance: `smelt --version` / `-V` and `smelt test --json`.
//!
//! `--version` prints one line naming the binary and its packaged version
//! and exits 0; an unknown flag beside it still exits 2. `smelt test --json`
//! renders the selection and verdict rows as one schema-valid object, and
//! the text answer is unchanged when the flag is absent.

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

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w96-{name}-{}", std::process::id()));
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

fn parse_one(stdout: &str) -> JsonValue {
    let trimmed = stdout.trim();
    let value = JsonValue::parse(trimmed).unwrap_or_else(|error| panic!("one object: {error}"));
    assert!(
        matches!(value, JsonValue::Object(_)),
        "the answer is one JSON object: {trimmed}"
    );
    value
}

#[test]
fn version_prints_one_line_and_exits_zero() {
    let dir = scratch("version");
    let (stdout, stderr, code) = run_at(&dir, &["--version"]);
    assert_eq!(code, Some(0), "--version exits 0: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "one line, got {stdout:?}");
    assert_eq!(
        lines[0],
        format!("smelt {}", env!("CARGO_PKG_VERSION")),
        "the packaged version is named"
    );
    let (short, _, short_code) = run_at(&dir, &["-V"]);
    assert_eq!(short_code, Some(0), "-V exits 0");
    assert_eq!(short, stdout, "-V and --version print the same line");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_flag_beside_version_still_exits_two() {
    let dir = scratch("version-flag");
    let (_, stderr, code) = run_at(&dir, &["--version", "--nope"]);
    assert_eq!(
        code,
        Some(2),
        "an unknown flag is a usage mistake: {stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_json_emits_one_schema_valid_object() {
    let dir = scratch("test-json");
    copy_fixture_into(&dir);
    let (stdout, stderr, code) = run_at(&dir.join("two_crate"), &["test", "--json"]);
    assert_eq!(code, Some(0), "smelt test --json failed: {stderr}");
    let object = parse_one(&stdout);
    let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");
    schema
        .validate(&object, "test")
        .unwrap_or_else(|error| panic!("the test object validates against cli.v1: {error}"));
    assert_eq!(
        object.get("command").and_then(JsonValue::as_str),
        Some("test"),
        "the object names the command"
    );
    let rows = object
        .get("tests")
        .and_then(JsonValue::as_array)
        .expect("tests is an array");
    for row in rows {
        assert!(
            row.get("crate")
                .and_then(JsonValue::as_str)
                .is_some_and(|s| !s.is_empty()),
            "a row names its crate: {row}"
        );
        let status = row
            .get("status")
            .and_then(JsonValue::as_str)
            .expect("a row names its status");
        assert!(
            status == "ran" || status == "stored",
            "a row's status is ran or stored: {status}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_plain_test_answer_is_unchanged() {
    let dir = scratch("test-text");
    copy_fixture_into(&dir);
    let (text, stderr, code) = run_at(&dir.join("two_crate"), &["test"]);
    assert_eq!(code, Some(0), "smelt test failed: {stderr}");
    assert!(
        text.contains("smelt test ") && text.contains("selection: "),
        "the text report is the same one: {text}"
    );
    assert!(
        !text.trim_start().starts_with('{'),
        "the text answer is not a JSON object: {text}"
    );
    let _ = fs::remove_dir_all(&dir);
}
