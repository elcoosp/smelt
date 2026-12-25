//! W80 acceptance: `smelt repair [--json]`, the CLI surface over
//! `smelt_cas::repair_store`.
//!
//! A fresh directory has no records store and is not an error: repair
//! reports the absent store and exits 0. A clean store reports nothing to
//! repair and exits 0. A store with a torn tail is repaired, exits 0, and
//! `smelt verify` afterwards exits 0. A store with a corrupted record exits
//! 3 with the remaining finding in the `--json` array. Malformed argv exits 2.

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
use smelt_cas::{FileStore, Key, Store, Tag};

const BLOB: u16 = Tag::Blob.pack(false);

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w80-repair-{name}-{}", std::process::id()));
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

/// Commit one blob into the checkout's records store arena.
fn committed_store(dir: &Path, payload: &[u8]) {
    let path = dir.join("target/smelt/records.cas");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut store = FileStore::create(&path).expect("the store creates");
    store
        .insert(Key::of(payload), BLOB, payload)
        .expect("the blob inserts");
    store.commit().expect("the records commit");
}

/// Append bytes past the last walkable segment — a torn tail.
fn tear_tail(dir: &Path) {
    let path = dir.join("target/smelt/records.cas");
    let mut bytes = fs::read(&path).expect("the store bytes read");
    bytes.extend_from_slice(&[0xAB; 20]);
    fs::write(&path, &bytes).expect("the torn store writes");
}

/// Flip one byte inside `payload` wherever it lives in the store file.
fn corrupt_payload_byte(dir: &Path, payload: &[u8]) {
    let path = dir.join("target/smelt/records.cas");
    let bytes = fs::read(&path).expect("the store bytes read");
    let start = bytes
        .windows(payload.len())
        .position(|window| window == payload)
        .expect("the payload lives in the arena");
    let mut corrupted = bytes;
    corrupted[start + 10] ^= 0xFF;
    fs::write(&path, &corrupted).expect("the corrupted store writes");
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

#[test]
fn repair_on_a_fresh_dir_reports_an_absent_store_and_exits_zero() {
    let dir = scratch("fresh");
    let (stdout, stderr, code) = run_at(&dir, &["repair"]);
    assert_eq!(code, Some(0), "repair on a fresh dir exits 0: {stderr}");
    assert!(
        stdout.contains("records store: absent"),
        "the text report names the absent store: {stdout}"
    );
    assert!(
        stdout.contains("nothing to repair"),
        "the absent store has nothing to repair: {stdout}"
    );

    let (stdout, stderr, code) = run_at(&dir, &["repair", "--json"]);
    assert_eq!(
        code,
        Some(0),
        "repair --json on a fresh dir exits 0: {stderr}"
    );
    let value = parsed_object(&stdout);
    validate(&value, "repair");
    assert_eq!(
        value.get("command").and_then(JsonValue::as_str),
        Some("repair")
    );
    assert_eq!(
        value.get("present").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value.get("trimmed_bytes").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        value.get("head_reset").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value
            .get("findings")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(0)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn repair_on_a_clean_store_reports_nothing_to_repair_and_exits_zero() {
    let dir = scratch("clean");
    let payload = vec![b'q'; 400];
    committed_store(&dir, &payload);
    let path = dir.join("target/smelt/records.cas");
    let before = fs::read(&path).expect("the clean store reads");

    let (stdout, stderr, code) = run_at(&dir, &["repair"]);
    assert_eq!(code, Some(0), "a clean store exits 0: {stderr}");
    assert!(
        stdout.contains("nothing to repair"),
        "the text report says nothing to repair: {stdout}"
    );
    assert!(
        stdout.contains("summary: clean"),
        "the clean summary is clean: {stdout}"
    );
    assert_eq!(
        fs::read(&path).expect("the clean store rereads"),
        before,
        "repair must not touch a clean store"
    );

    let (stdout, stderr, code) = run_at(&dir, &["repair", "--json"]);
    assert_eq!(code, Some(0), "a clean store --json exits 0: {stderr}");
    let value = parsed_object(&stdout);
    validate(&value, "repair");
    assert_eq!(
        value.get("present").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        value.get("trimmed_bytes").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        value.get("head_reset").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value
            .get("findings")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(0)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn repair_trims_a_torn_tail_and_verify_afterwards_exits_zero() {
    let dir = scratch("torn");
    let payload = vec![b'x'; 400];
    committed_store(&dir, &payload);
    tear_tail(&dir);

    let (stdout, stderr, code) = run_at(&dir, &["repair"]);
    assert_eq!(code, Some(0), "a torn tail repairs and exits 0: {stderr}");
    assert!(
        stdout.contains("20 bytes trimmed"),
        "the text report names the trimmed bytes: {stdout}"
    );
    assert!(
        stdout.contains("head reset: false"),
        "the healthy head slots were not reset: {stdout}"
    );
    assert!(
        stdout.contains("summary: clean"),
        "no findings remain after the trim: {stdout}"
    );

    let (_, stderr, code) = run_at(&dir, &["verify"]);
    assert_eq!(code, Some(0), "verify after repair exits 0: {stderr}");

    let (stdout, stderr, code) = run_at(&dir, &["repair", "--json"]);
    assert_eq!(
        code,
        Some(0),
        "repair --json after repair exits 0: {stderr}"
    );
    let value = parsed_object(&stdout);
    validate(&value, "repair");
    assert_eq!(
        value.get("present").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        value.get("trimmed_bytes").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        value
            .get("findings")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(0)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn repair_on_a_corrupted_record_exits_three_and_reports_the_finding() {
    let dir = scratch("corrupt");
    let payload = vec![b'k'; 450];
    committed_store(&dir, &payload);
    corrupt_payload_byte(&dir, &payload);

    let (stdout, stderr, code) = run_at(&dir, &["repair"]);
    assert_eq!(code, Some(3), "a corrupted record exits 3: {stderr}");
    assert!(
        stdout.contains("finding: record-crc offset"),
        "the text report names the record CRC finding: {stdout}"
    );

    let (stdout, stderr, code) = run_at(&dir, &["repair", "--json"]);
    assert_eq!(code, Some(3), "corrupted repair --json exits 3: {stderr}");
    let value = parsed_object(&stdout);
    validate(&value, "repair");
    assert_eq!(
        value.get("present").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        value.get("trimmed_bytes").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        value.get("head_reset").and_then(JsonValue::as_bool),
        Some(false)
    );
    let findings = value
        .get("findings")
        .and_then(JsonValue::as_array)
        .expect("findings is an array");
    assert!(
        findings.iter().any(|finding| {
            finding.get("kind").and_then(JsonValue::as_str) == Some("record-crc")
                && finding.get("offset").and_then(JsonValue::as_u64).is_some()
        }),
        "a record-crc finding with an offset is reported: {stdout}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn repair_refuses_malformed_argv_with_exit_two() {
    let dir = scratch("usage");
    let (_, stderr, code) = run_at(&dir, &["repair", "extra"]);
    assert_eq!(code, Some(2), "repair extra is a usage error: {stderr}");
    assert!(stderr.contains("error"), "the refusal explains: {stderr}");
    let (_, _, code) = run_at(&dir, &["repair", "--json", "--json"]);
    assert_eq!(code, Some(2), "a repeated --json is a usage error");
    fs::remove_dir_all(&dir).unwrap();
}
