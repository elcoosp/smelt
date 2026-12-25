//! The §2.1 CLI contract's `--json` half, end to end through the real
//! binary.
//!
//! `docs/ARCHITECTURE.md` §2.1, the CLI contract paragraph ("canonized
//! from `crates/smelt/src/cli.rs`, extended here"), pins exactly this
//! sentence — the acceptance criterion every test below encodes:
//!
//! > "`--json` on `du`/`why`/`build` emits one JSON object (schema in
//! >  `schema/cli.v1.json`, drift-checked like the protocol schema)."
//!
//! Three seams are pinned here, each against the real `smelt` binary
//! (`CARGO_BIN_EXE_smelt`, real worker processes for the build rows):
//!
//! * **one JSON object** — the stdout of a `--json` invocation is exactly
//!   one object, parseable whole, with the command's field set;
//! * **the schema** — every emitted object validates against
//!   `schema/cli.v1.json`, the file the contract names; the embedded
//!   `smelt::json::SCHEMA_TEXT` must be byte-identical to that file, so
//!   the binary and the file cannot drift apart;
//! * **the drift check has teeth** — a mutated object (an extra field,
//!   a wrong type) must fail [`smelt::json::Schema::validate`], and the
//!   schema file's version must match [`smelt::json::SCHEMA_VERSION`]
//!   (the §2.3.1 protocol's `proto_version` handshake-byte convention).
//!
//! The build rows drive the checked-in two-crate fixture
//! (`crates/smelt/fixtures/two_crate/`) through scratch copies, exactly
//! like `m2_build_why.rs`; nothing here mirrors the machinery.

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
use std::sync::OnceLock;

use smelt::json::{JsonValue, SCHEMA_TEXT, SCHEMA_VERSION, Schema};
use smelt_cas::usage;

/// Copy the checked-in fixture into a scratch workspace: builds write
/// `target/`, and the source fixture must stay pristine.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-cli-json-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir creates");
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("copy dir creates");
    for entry in fs::read_dir(from).expect("fixture dir reads") {
        let entry = entry.expect("fixture entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("entry type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("fixture file copies");
        }
    }
}

/// The cargo-built `smelt-driver` binary, built once and copied to a
/// stable path no concurrent cargo build can replace mid-test.
fn stable_driver() -> &'static Path {
    static DRIVER: OnceLock<PathBuf> = OnceLock::new();
    DRIVER.get_or_init(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let status = Command::new(cargo)
            .args(["build", "-p", "smelt-driver", "--bin", "smelt-driver"])
            .current_dir(&root)
            .status()
            .expect("cargo starts");
        assert!(
            status.success(),
            "smelt-driver builds for the cli_json rows"
        );
        let built = PathBuf::from(env!("CARGO_BIN_EXE_smelt"))
            .parent()
            .map(|dir| dir.join("smelt-driver"))
            .expect("the smelt binary names its target dir");
        assert!(
            built.is_file(),
            "the smelt-driver binary is missing at {}",
            built.display()
        );
        let stable =
            std::env::temp_dir().join(format!("smelt-cli-json-driver-{}", std::process::id()));
        fs::copy(&built, &stable).expect("the driver binary copies to a stable path");
        stable
    })
}

/// Run the real `smelt` binary in `dir`.
fn run_at(dir: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .args(args)
        .current_dir(dir)
        .env("SMELT_DRIVER_BINARY", stable_driver())
        .output()
        .expect("smelt binary runs");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

/// The `schema/cli.v1.json` file the contract names, read from the repo.
fn schema_file_text() -> String {
    fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/cli.v1.json"))
        .expect("schema/cli.v1.json reads")
}

/// Parse the whole stdout as exactly one JSON object (the contract's "one
/// JSON object"): no trailing text, no second object, top level an object.
fn one_object(stdout: &str) -> JsonValue {
    let value = JsonValue::parse(stdout.trim_end())
        .unwrap_or_else(|error| panic!("stdout parses as one JSON object: {error}"));
    assert!(
        matches!(value, JsonValue::Object(_)),
        "the object is top-level: {value}"
    );
    value
}

/// Validate against the schema the contract names, with the command the
/// object must carry.
fn assert_schema_valid(value: &JsonValue, command: &str) {
    let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");
    schema
        .validate(value, command)
        .unwrap_or_else(|error| panic!("{command} object validates against cli.v1: {error}"));
}

fn field_str<'a>(value: &'a JsonValue, name: &str) -> &'a str {
    value
        .get(name)
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("field `{name}` is a string: {value}"))
}

fn field_u64(value: &JsonValue, name: &str) -> u64 {
    value
        .get(name)
        .and_then(JsonValue::as_u64)
        .unwrap_or_else(|| panic!("field `{name}` is a u64: {value}"))
}

#[test]
fn du_json_emits_one_schema_valid_object() {
    let dir = scratch("du");
    // A tree with one plain file and one hardlinked clone, so the shared
    // fields carry real accounting state.
    fs::create_dir_all(dir.join("a")).expect("tree lays out");
    fs::write(dir.join("a/one.bin"), vec![7_u8; 4096]).expect("file writes");
    fs::create_dir_all(dir.join("b")).expect("tree lays out");
    fs::hard_link(dir.join("a/one.bin"), dir.join("b/one.bin")).expect("clone links");

    let (stdout, stderr, code) = run_at(&dir, &["du", "--json", "a"]);
    assert_eq!(code, Some(0), "du --json failed: {stderr}");
    let object = one_object(&stdout);
    assert_schema_valid(&object, "du");
    assert_eq!(field_str(&object, "command"), "du");
    assert_eq!(
        field_u64(&object, "files"),
        usage(&dir.join("a")).expect("usage walks").file_count,
        "the object's files field is the real walk's count"
    );
    assert_eq!(
        field_u64(&object, "logical"),
        usage(&dir.join("a")).expect("usage walks").logical,
    );

    // Determinism (INV-03): two runs render byte-identical objects.
    let (stdout_again, _, _) = run_at(&dir, &["du", "--json", "a"]);
    assert_eq!(stdout, stdout_again, "du --json is deterministic");

    fs::remove_dir_all(&dir).expect("scratch clears");
}

#[test]
fn build_json_emits_one_schema_valid_object_through_real_workers() {
    let dir = scratch("build");
    copy_fixture_into(&dir);

    let (stdout, stderr, code) = run_at(&dir, &["build", "--json"]);
    assert_eq!(code, Some(0), "build --json failed: {stderr}");
    let object = one_object(&stdout);
    assert_schema_valid(&object, "build");
    assert_eq!(field_str(&object, "command"), "build");
    assert_eq!(field_str(&object, "profile"), "dev");
    let units = object
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units is an array");
    assert_eq!(units.len(), 2, "both fixture units report: {object}");
    for unit in units {
        assert_ne!(field_str(unit, "package"), "", "package names itself");
        assert_ne!(
            field_str(unit, "output_key"),
            "",
            "output_key names the bytes"
        );
        let rlib = PathBuf::from(field_str(unit, "rlib"));
        assert!(rlib.is_file(), "the unit's rlib exists: {}", rlib.display());
    }

    // The no-op path: the second build answers without workers, and the
    // object says so in the same schema'd shape.
    let (stdout, stderr, code) = run_at(&dir, &["build", "--json"]);
    assert_eq!(code, Some(0), "no-op build --json failed: {stderr}");
    let object = one_object(&stdout);
    assert_schema_valid(&object, "build");
    assert_eq!(
        object.get("already_built").and_then(JsonValue::as_bool),
        Some(true),
        "the no-op path reports already_built: {object}"
    );

    fs::remove_dir_all(&dir).expect("scratch clears");
}

#[test]
fn build_release_json_emits_the_export_fields() {
    let dir = scratch("release");
    copy_fixture_into(&dir);

    let (stdout, stderr, code) = run_at(&dir, &["build", "--release", "--json"]);
    assert_eq!(code, Some(0), "build --release --json failed: {stderr}");
    let object = one_object(&stdout);
    assert_schema_valid(&object, "build");
    assert_eq!(field_str(&object, "profile"), "release");
    let artifact = field_str(&object, "artifact");
    assert!(
        !artifact.is_empty(),
        "the export names its artifact: {object}"
    );
    assert!(
        Path::new(artifact).is_file(),
        "the artifact exists: {artifact}"
    );
    assert!(
        !field_str(&object, "uuid").is_empty(),
        "the export carries the content UUID"
    );

    fs::remove_dir_all(&dir).expect("scratch clears");
}

#[test]
fn why_json_emits_one_schema_valid_object() {
    let dir = scratch("why");
    copy_fixture_into(&dir);
    let (first_stdout, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "first build failed: {stderr}");
    assert!(
        first_stdout.contains("liba"),
        "the fixture builds: {first_stdout}"
    );

    // Edit libb only, rebuild, then ask why — the source group's diff is
    // the answer, and the object carries it in the schema'd shape.
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 3\n}\n",
    )
    .expect("libb rewrites");
    let (rerun_stdout, stderr, code) = run_at(&dir, &["build"]);
    assert_eq!(code, Some(0), "rerun build failed: {stderr}");
    assert!(
        rerun_stdout.contains("[rebuilt]"),
        "libb rebuilt: {rerun_stdout}"
    );

    let (stdout, stderr, code) = run_at(&dir, &["why", "--json"]);
    assert_eq!(code, Some(0), "why --json failed: {stderr}");
    let object = one_object(&stdout);
    assert_schema_valid(&object, "why");
    let units = object
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units is an array");
    let libb = units
        .iter()
        .find(|unit| field_str(unit, "package") == "libb")
        .expect("libb reports");
    assert!(
        libb.get("reran").and_then(JsonValue::as_bool) == Some(true),
        "libb reran: {libb}"
    );
    let changed = libb
        .get("changed")
        .and_then(JsonValue::as_array)
        .expect("changed is an array");
    assert!(
        changed
            .iter()
            .any(|group| field_str(group, "group") == "source"),
        "the source group explains the rerun: {libb}"
    );

    // A package scope narrows the object the same way the text report does.
    let (stdout, stderr, code) = run_at(&dir, &["why", "--json", "liba"]);
    assert_eq!(code, Some(0), "scoped why --json failed: {stderr}");
    let scoped = one_object(&stdout);
    assert_schema_valid(&scoped, "why");
    assert_eq!(field_str(&scoped, "package"), "liba");

    fs::remove_dir_all(&dir).expect("scratch clears");
}

#[test]
fn the_schema_file_and_the_embedded_text_cannot_drift() {
    assert_eq!(
        schema_file_text(),
        SCHEMA_TEXT,
        "schema/cli.v1.json is exactly what the binary embeds"
    );
    let schema = Schema::parse(SCHEMA_TEXT).expect("the schema parses");
    assert_eq!(schema.version, SCHEMA_VERSION);
    for command in ["du", "why", "build"] {
        assert!(
            schema.command(command).is_some(),
            "the schema covers `{command}` (§2.1's --json surface)"
        );
    }
}

#[test]
fn a_drifted_object_fails_validation() {
    // §3.7 planted-bug control: the checks must have teeth. Each drift —
    // an extra field, a missing field, a wrong type — must be caught.
    let dir = scratch("drift");
    fs::write(dir.join("one.bin"), vec![1_u8; 64]).expect("file writes");
    let (stdout, stderr, code) = run_at(&dir, &["du", "--json"]);
    assert_eq!(code, Some(0), "du --json failed: {stderr}");
    let object = one_object(&stdout);
    let schema = Schema::parse(SCHEMA_TEXT).expect("the schema parses");

    // An extra field is drift: the emitter's field set moved without the
    // schema moving.
    let mut extra = object.clone();
    if let JsonValue::Object(fields) = &mut extra {
        fields.push(("budget_us".to_owned(), JsonValue::Uint(1)));
    }
    assert!(
        schema.validate(&extra, "du").is_err(),
        "an extra field must fail validation: {extra}"
    );

    // A missing required field is drift.
    let mut missing = object.clone();
    if let JsonValue::Object(fields) = &mut missing {
        fields.retain(|(name, _)| name != "logical");
    }
    assert!(
        schema.validate(&missing, "du").is_err(),
        "a missing required field must fail validation: {missing}"
    );

    // A wrong type is drift.
    let mut wrong_type = object.clone();
    if let JsonValue::Object(fields) = &mut wrong_type {
        for (name, value) in fields {
            if name == "logical" {
                *value = JsonValue::Str("2.0 KiB".to_owned());
            }
        }
    }
    assert!(
        schema.validate(&wrong_type, "du").is_err(),
        "a wrong-typed field must fail validation: {wrong_type}"
    );

    // The wrong command's schema must not accept the object.
    assert!(
        schema.validate(&object, "why").is_err(),
        "a du object is not a why object"
    );

    fs::remove_dir_all(&dir).expect("scratch clears");
}

#[test]
fn json_is_a_usage_error_off_the_contract_surface() {
    // §2.1 names exactly three commands for --json; everywhere else the
    // flag is a usage mistake (exit 2), never a guess.
    let dir = scratch("usage");
    fs::write(dir.join("one.bin"), vec![1_u8; 64]).expect("file writes");
    let (stdout, stderr, code) = run_at(&dir, &["gc", "--json"]);
    assert_eq!(code, Some(2), "gc --json is a usage error: {stdout}");
    assert!(stderr.contains("error"), "the refusal explains: {stderr}");

    let (_, stderr, code) = run_at(&dir, &["du", "--json", "--json"]);
    assert_eq!(code, Some(2), "a repeated --json is a usage error");
    assert!(stderr.contains("error"), "the refusal explains: {stderr}");

    fs::remove_dir_all(&dir).expect("scratch clears");
}
