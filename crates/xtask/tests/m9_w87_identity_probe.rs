//! W87 acceptance: the cross-checkout identity probe.
//!
//! `scripts/identity-probe.py` copies the `two_crate` fixture into two
//! temporary checkouts whose paths differ in depth and name, runs the real
//! `smelt build` and `smelt why --json` in each, and compares the recorded
//! content keys (`output_key` and `unit_key`). The same source tree must
//! derive the same key set from both paths: exit 0 and an identical set. A
//! fake smelt that derives path-bearing keys proves the failing arm names
//! the offending keys.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The script every case drives (the real artifact, not a copy).
fn script() -> PathBuf {
    repo_root().join("scripts/identity-probe.py")
}

/// The workspace root: `crates/xtask` sits two levels below it.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels below the root")
        .to_path_buf()
}

/// The workspace's built smelt binary, or `None` when it is absent.
fn smelt_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("SMELT_BIN") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    let local = repo_root().join("target/debug/smelt");
    local.is_file().then_some(local)
}

/// The fixture copied into a temp dir for the fake-binary case.
fn fixture_copy(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("smelt-w87-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let project = root.join("project");
    copy_tree(
        &repo_root().join("crates/smelt/fixtures/two_crate"),
        &project,
    );
    root
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the project copy is created");
    for entry in fs::read_dir(from).expect("the fixture is readable") {
        let entry = entry.expect("a fixture entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("an entry type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("a fixture file copies");
        }
    }
}

fn python(args: &[&str]) -> Command {
    let mut command = Command::new("python3");
    command.args(args);
    command
        .env_remove("CARGO")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("RUSTFLAGS");
    command
}

/// Every `"keys": [ ... ]` array's strings, in report order.
fn key_arrays(text: &str) -> Vec<Vec<String>> {
    let mut arrays = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("\"keys\": [") {
        let start = at + "\"keys\": [".len();
        let end = rest[start..].find(']').expect("the keys array closes") + start;
        let mut body = &rest[start..end];
        let mut keys = Vec::new();
        while let Some(open) = body.find('"') {
            let after = &body[open + 1..];
            let close = after.find('"').expect("a key string closes");
            keys.push(after[..close].to_owned());
            body = &after[close + 1..];
        }
        arrays.push(keys);
        rest = &rest[end + 1..];
    }
    arrays
}

#[test]
fn the_two_crate_fixture_derives_the_same_keys_from_both_checkouts() {
    let Some(smelt) = smelt_bin() else {
        eprintln!(
            "skipping m9_w87 identity probe: no built smelt binary \
             (checked SMELT_BIN and target/debug/smelt)"
        );
        return;
    };
    let project = repo_root().join("crates/smelt/fixtures/two_crate");
    let output = python(&[
        &script().display().to_string(),
        "--project",
        &project.display().to_string(),
        "--smelt-bin",
        &smelt.display().to_string(),
        "--json",
    ])
    .output()
    .expect("python3 runs the identity probe");
    assert!(
        output.status.success(),
        "the identity probe exits 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("the report is UTF-8");
    let arrays = key_arrays(&text);
    assert_eq!(arrays.len(), 2, "both runs report their key lists: {text}");
    assert!(
        !arrays[0].is_empty(),
        "run a derives at least one key: {text}"
    );
    assert!(
        !arrays[1].is_empty(),
        "run b derives at least one key: {text}"
    );
    let mut keys_a = arrays[0].clone();
    let mut keys_b = arrays[1].clone();
    keys_a.sort();
    keys_b.sort();
    assert_eq!(
        keys_a, keys_b,
        "the same source tree derives identical content keys from both checkouts"
    );
    assert!(
        text.contains("\"identical\": true"),
        "the report says the key sets are identical: {text}"
    );
    assert!(
        text.contains("\"only_in_a\": []") && text.contains("\"only_in_b\": []"),
        "the report carries no offending keys: {text}"
    );
}

/// A stand-in smelt whose keys encode the checkout directory name, so the
/// two probe runs disagree.
const FAKE_SMELT: &str = r#"#!/bin/sh
name=$(basename "$PWD")
case "$1" in
  build)
    printf '{"command":"build","units":[{"package":"liba","name":"liba","output_key":"out-%s"}]}\n' "$name"
    ;;
  why)
    printf '{"command":"why","units":[{"package":"liba","name":"liba","unit_key":"unit-%s"}]}\n' "$name"
    ;;
  *)
    exit 2
    ;;
esac
"#;

#[test]
fn a_path_bearing_key_fails_the_probe_and_is_named() {
    let root = fixture_copy("fake");
    let project = root.join("project");
    let fake = root.join("smelt");
    fs::write(&fake, FAKE_SMELT).expect("the fake smelt is written");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))
        .expect("the fake smelt is executable");
    let output = python(&[
        &script().display().to_string(),
        "--project",
        &project.display().to_string(),
        "--smelt-bin",
        &fake.display().to_string(),
    ])
    .output()
    .expect("python3 runs the identity probe");
    let stdout = String::from_utf8(output.stdout).expect("the table is UTF-8");
    assert_eq!(
        output.status.code(),
        Some(1),
        "a differing key set fails the probe: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("out-checkout-one")
            && stdout.contains("out-second-checkout-long-name")
            && stdout.contains("unit-checkout-one")
            && stdout.contains("unit-second-checkout-long-name"),
        "the table names every offending key: {stdout}"
    );
    assert!(
        stdout.contains("only in run a") && stdout.contains("only in run b"),
        "the table marks the side each offending key appeared on: {stdout}"
    );
    let _ = fs::remove_dir_all(&root);
}
