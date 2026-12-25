//! W86 acceptance: `smelt clean [--dry-run] [--json]` and
//! `smelt gc --dry-run [--json]`.
//!
//! `smelt clean` removes this checkout's own smelt artifacts under
//! `target/`: the records store arena, the wrap cache, and the per-crate
//! incremental session directories the codegen plugin publishes
//! (`s-...-working` / `s-...-final`). A dry run reports the same counts and
//! removes nothing. `smelt gc --dry-run` reports the numbers the real
//! collection would reap without reaping anything. Malformed argv exits 2.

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
    dir.push(format!("smelt-m9-w86-clean-{name}-{}", std::process::id()));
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

fn section<'a>(value: &'a JsonValue, name: &str) -> &'a JsonValue {
    value
        .get("sections")
        .and_then(JsonValue::as_array)
        .expect("sections is an array")
        .iter()
        .find(|section| section.get("name").and_then(JsonValue::as_str) == Some(name))
        .unwrap_or_else(|| panic!("section {name} is present"))
}

#[test]
fn clean_dry_run_on_a_fresh_dir_reports_absent_sections_and_removes_nothing() {
    let dir = scratch("fresh");
    let (stdout, stderr, code) = run_at(&dir, &["clean", "--dry-run"]);
    assert_eq!(code, Some(0), "a fresh clean exits 0: {stderr}");
    for name in ["records", "wrap-cas", "incremental"] {
        assert!(
            stdout.contains(&format!("{name}: absent")),
            "the text report names {name} as absent: {stdout}"
        );
    }
    assert!(
        !dir.join("target").exists(),
        "a fresh dry-run creates nothing under target"
    );

    let (stdout, stderr, code) = run_at(&dir, &["clean", "--dry-run", "--json"]);
    assert_eq!(code, Some(0), "clean --dry-run --json exits 0: {stderr}");
    let value = parsed_object(&stdout);
    validate(&value, "clean");
    assert_eq!(
        value.get("command").and_then(JsonValue::as_str),
        Some("clean")
    );
    assert_eq!(
        value.get("dry_run").and_then(JsonValue::as_bool),
        Some(true)
    );
    for name in ["records", "wrap-cas", "incremental"] {
        let row = section(&value, name);
        assert_eq!(row.get("present").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(row.get("files").and_then(JsonValue::as_u64), Some(0));
        assert_eq!(row.get("bytes").and_then(JsonValue::as_u64), Some(0));
        assert_eq!(row.get("removed").and_then(JsonValue::as_bool), Some(false));
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn clean_counts_a_populated_wrap_cache_then_removes_it_for_real() {
    let dir = scratch("wrap");
    let cache = dir.join("target/smelt/wrap-cas");
    let nested = cache.join("ab/cd");
    fs::create_dir_all(&nested).unwrap();
    fs::write(cache.join("one.bin"), vec![b'a'; 100]).unwrap();
    fs::write(nested.join("two.bin"), vec![b'b'; 250]).unwrap();

    let (stdout, stderr, code) = run_at(&dir, &["clean", "--dry-run"]);
    assert_eq!(code, Some(0), "clean --dry-run exits 0: {stderr}");
    assert!(
        stdout.contains("wrap-cas: present, 2 files, 350 bytes, would remove"),
        "the dry-run reports the wrap cache counts: {stdout}"
    );
    assert!(
        cache.join("one.bin").exists(),
        "the dry-run removes nothing"
    );

    let (stdout, stderr, code) = run_at(&dir, &["clean", "--json"]);
    assert_eq!(code, Some(0), "clean --json exits 0: {stderr}");
    let value = parsed_object(&stdout);
    validate(&value, "clean");
    assert_eq!(
        value.get("dry_run").and_then(JsonValue::as_bool),
        Some(false)
    );
    let row = section(&value, "wrap-cas");
    assert_eq!(row.get("present").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(row.get("files").and_then(JsonValue::as_u64), Some(2));
    assert_eq!(row.get("bytes").and_then(JsonValue::as_u64), Some(350));
    assert_eq!(row.get("removed").and_then(JsonValue::as_bool), Some(true));
    assert!(!cache.exists(), "the real clean removes the wrap cache");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn clean_removes_the_incremental_session_directories_only() {
    let dir = scratch("incremental");
    let root = dir.join("target/smelt/incremental");
    let crate_dir = root.join("liba-0123abcd");
    let working = crate_dir.join("s-20260101-000000-abc-working");
    let finalised = crate_dir.join("s-20260102-000000-def-final");
    fs::create_dir_all(&working).unwrap();
    fs::create_dir_all(&finalised).unwrap();
    fs::write(working.join("dep-graph.bin"), vec![b'w'; 40]).unwrap();
    fs::write(finalised.join("query-cache.bin"), vec![b'f'; 60]).unwrap();
    let unrelated = crate_dir.join("not-a-session");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("keep.txt"), b"keep").unwrap();

    let (stdout, stderr, code) = run_at(&dir, &["clean"]);
    assert_eq!(code, Some(0), "clean exits 0: {stderr}");
    assert!(
        stdout.contains("incremental: present, 2 files, 100 bytes, removed"),
        "the incremental session directories are counted and removed: {stdout}"
    );
    assert!(!working.exists() && !finalised.exists());
    assert!(
        unrelated.join("keep.txt").exists(),
        "only the plugin's session directories are removed"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_real_clean_never_removes_a_file_outside_target() {
    let dir = scratch("outside");
    let outside = dir.join("src");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("main.rs"), b"fn main() {}\n").unwrap();
    fs::write(dir.join("notes.txt"), b"keep me\n").unwrap();
    let cache = dir.join("target/smelt/wrap-cas");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("entry.bin"), vec![b'c'; 12]).unwrap();

    let (_, stderr, code) = run_at(&dir, &["clean"]);
    assert_eq!(code, Some(0), "clean exits 0: {stderr}");
    assert!(!cache.exists(), "the wrap cache was removed");
    assert!(
        outside.join("main.rs").exists(),
        "clean never touches files outside target/"
    );
    assert!(
        dir.join("notes.txt").exists(),
        "clean never touches a file at the checkout root"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn gc_dry_run_reports_without_reaping() {
    let dir = scratch("gc-dry");

    // A planted checkout: one committed store carrying a certificate that
    // names `latest`, plus a superseded record the real gc would collect.
    let records_path = dir.join("target/smelt/records.cas");
    fs::create_dir_all(records_path.parent().unwrap()).unwrap();
    let latest = Key::of(b"w86-latest-answer");
    let garbage = Key::of(b"w86-superseded-garbage");
    let cert_key = smelt_driver::generation_certificate_key(&dir);
    let mut store = FileStore::create(&records_path).expect("the store creates");
    store
        .insert(latest, BLOB, b"w86-latest-answer")
        .expect("the answer inserts");
    store
        .insert(garbage, BLOB, b"w86-superseded-garbage")
        .expect("the garbage inserts");
    let mut certificate = Vec::with_capacity(64);
    certificate.extend_from_slice(latest.as_bytes());
    certificate.extend_from_slice(&[0_u8; 32]);
    store
        .insert(cert_key, Tag::Certificate.pack(false), &certificate)
        .expect("the certificate inserts");
    store.commit().expect("the records commit");

    // A stale lease the real gc would reap.
    let lease_dir = dir.join("target/smelt/run/leases");
    fs::create_dir_all(&lease_dir).unwrap();
    let stale_lease = lease_dir.join("4000000000.lease");
    fs::write(&stale_lease, b"not a decodable lease, but a stale file").unwrap();

    let (stdout, stderr, code) = run_at(&dir, &["gc", "--dry-run"]);
    assert_eq!(code, Some(0), "gc --dry-run exits 0: {stderr}");
    assert!(
        stdout.contains("records: kept 2, collected 1"),
        "the dry-run reports the reaped record: {stdout}"
    );
    assert!(
        stdout.contains("1 stale reaped"),
        "the dry-run reports the stale lease: {stdout}"
    );

    let (stdout, stderr, code) = run_at(&dir, &["gc", "--dry-run", "--json"]);
    assert_eq!(code, Some(0), "gc --dry-run --json exits 0: {stderr}");
    let value = parsed_object(&stdout);
    validate(&value, "gc");
    assert_eq!(
        value.get("dry_run").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(value.get("kept").and_then(JsonValue::as_u64), Some(2));
    assert_eq!(value.get("collected").and_then(JsonValue::as_u64), Some(1));
    assert_eq!(
        value.get("leases_stale").and_then(JsonValue::as_u64),
        Some(1)
    );

    let after = FileStore::open(&records_path).expect("the store reopens");
    assert!(
        after.get(&garbage).unwrap().is_some(),
        "gc --dry-run must not reap the superseded record"
    );
    assert!(
        after.get(&latest).unwrap().is_some(),
        "the answer of record survives"
    );
    assert!(
        stale_lease.exists(),
        "gc --dry-run must not unlink the stale lease"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn help_lists_clean_and_malformed_argv_exits_two() {
    let dir = scratch("usage");
    let (stdout, stderr, code) = run_at(&dir, &["--help"]);
    assert_eq!(code, Some(0), "--help exits 0: {stderr}");
    assert!(
        stdout.contains("clean [--dry-run]"),
        "--help lists clean: {stdout}"
    );
    assert!(
        stdout.contains("gc [--dry-run]"),
        "--help lists gc --dry-run: {stdout}"
    );

    let (_, stderr, code) = run_at(&dir, &["clean", "extra"]);
    assert_eq!(code, Some(2), "clean extra is a usage error: {stderr}");
    assert!(stderr.contains("error"), "the refusal explains: {stderr}");

    let (_, stderr, code) = run_at(&dir, &["gc", "--dry-run", "--dry-run"]);
    assert_eq!(
        code,
        Some(2),
        "a repeated --dry-run is a usage error: {stderr}"
    );
    fs::remove_dir_all(&dir).unwrap();
}
