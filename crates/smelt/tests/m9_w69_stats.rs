//! W69 acceptance: `smelt stats`, the cumulative usage report over a
//! checkout's smelt artifacts.
//!
//! Absent artifacts are honest zero/`null` rows, never an error: a fresh
//! temp dir reports zero wrap entries and absent store/report. A real
//! build turns the store section non-zero; a hand-populated wrap cache is
//! counted and summed; text mode names every section and `--help` lists
//! the command; malformed argv exits 2.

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
    dir.push(format!("smelt-m9-w69-stats-{name}-{}", std::process::id()));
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

fn parsed_stats(stdout: &str) -> JsonValue {
    let value = JsonValue::parse(stdout.trim_end()).expect("stdout parses as one object");
    let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");
    schema
        .validate(&value, "stats")
        .unwrap_or_else(|error| panic!("stats object validates against cli.v1: {error}"));
    assert_eq!(
        value.get("command").and_then(JsonValue::as_str),
        Some("stats")
    );
    value
}

#[test]
fn stats_json_in_a_fresh_dir_reports_zero_and_absent_sections() {
    let dir = scratch("fresh");
    let (stdout, stderr, code) = run_at(&dir, &["stats", "--json"]);
    assert_eq!(code, Some(0), "stats --json failed: {stderr}");
    let value = parsed_stats(&stdout);
    assert_eq!(
        value.get("wrap_entries").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(value.get("wrap_bytes").and_then(JsonValue::as_u64), Some(0));
    assert_eq!(
        value.get("store_present").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value.get("store_bytes").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(value.get("store_records"), Some(&JsonValue::Null));
    assert_eq!(value.get("store_arena_records"), Some(&JsonValue::Null));
    assert_eq!(
        value.get("report_present").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(value.get("report_units"), Some(&JsonValue::Null));
    assert_eq!(value.get("report_reused"), Some(&JsonValue::Null));
    assert_eq!(value.get("report_rebuilt"), Some(&JsonValue::Null));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stats_reports_non_zero_store_bytes_after_a_real_build() {
    let dir = scratch("built");
    copy_fixture_into(&dir);
    let (_, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "build failed: {stderr}");

    let (stdout, stderr, code) = run_at(&dir, &["stats", "--json"]);
    assert_eq!(code, Some(0), "stats --json failed: {stderr}");
    let value = parsed_stats(&stdout);
    assert_eq!(
        value.get("store_present").and_then(JsonValue::as_bool),
        Some(true)
    );
    let store_bytes = value
        .get("store_bytes")
        .and_then(JsonValue::as_u64)
        .expect("store_bytes is a u64");
    assert!(
        store_bytes > 0,
        "the store reports non-zero bytes: {stdout}"
    );
    assert!(
        value
            .get("store_records")
            .and_then(JsonValue::as_u64)
            .is_some_and(|records| records > 0),
        "the records store counts its records: {stdout}"
    );
    assert_eq!(
        value.get("report_present").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        value.get("report_units").and_then(JsonValue::as_u64),
        Some(2)
    );
    let reused = value
        .get("report_reused")
        .and_then(JsonValue::as_u64)
        .expect("report_reused on a recorded build");
    let rebuilt = value
        .get("report_rebuilt")
        .and_then(JsonValue::as_u64)
        .expect("report_rebuilt on a recorded build");
    assert_eq!(reused + rebuilt, 2, "{stdout}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stats_counts_and_sums_hand_populated_wrap_entries() {
    let dir = scratch("wrap");
    let wrap = dir.join("target/smelt/wrap-cas");
    fs::create_dir_all(wrap.join("entry-one")).unwrap();
    fs::create_dir_all(wrap.join("entry-two/nested")).unwrap();
    fs::create_dir_all(wrap.join(".tmp-ignored")).unwrap();
    fs::write(wrap.join("entry-one/a.bin"), [0_u8; 10]).unwrap();
    fs::write(wrap.join("entry-two/nested/b.bin"), [0_u8; 5]).unwrap();
    fs::write(wrap.join(".tmp-ignored/c.bin"), [0_u8; 7]).unwrap();

    let (stdout, stderr, code) = run_at(&dir, &["stats", "--json"]);
    assert_eq!(code, Some(0), "stats --json failed: {stderr}");
    let value = parsed_stats(&stdout);
    assert_eq!(
        value.get("wrap_entries").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        value.get("wrap_bytes").and_then(JsonValue::as_u64),
        Some(15)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stats_text_prints_section_headers_and_help_lists_the_command() {
    let dir = scratch("text");
    let (stdout, stderr, code) = run_at(&dir, &["stats"]);
    assert_eq!(code, Some(0), "stats failed: {stderr}");
    assert!(stdout.contains("smelt stats"), "{stdout}");
    assert!(stdout.contains("wrap cache:"), "{stdout}");
    assert!(stdout.contains("records store: absent"), "{stdout}");
    assert!(stdout.contains("build report: absent"), "{stdout}");

    let (help, stderr, code) = run_at(&dir, &["--help"]);
    assert_eq!(code, Some(0), "--help failed: {stderr}");
    assert!(help.contains("stats"), "help lists stats: {help}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stats_refuses_malformed_argv_with_exit_two() {
    let dir = scratch("malformed");
    let (_, stderr, code) = run_at(&dir, &["stats", "extra"]);
    assert_eq!(
        code,
        Some(2),
        "a surplus argument is a usage mistake: {stderr}"
    );
    let (_, stderr, code) = run_at(&dir, &["stats", "--json", "--json"]);
    assert_eq!(
        code,
        Some(2),
        "a repeated flag is a usage mistake: {stderr}"
    );
    fs::remove_dir_all(&dir).unwrap();
}
