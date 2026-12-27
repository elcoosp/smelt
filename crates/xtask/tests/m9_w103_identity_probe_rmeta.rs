//! W103 acceptance: the identity probe also compares the `.rmeta` bytes.
//!
//! The `deps` read key is the hash of a dependency's `.rmeta`, so bytes
//! that carry the checkout path would move that key even when every
//! recorded key matches (the W87 finding, fixed by W102's path remap).
//! The probe hashes `target/smelt/out/*.rmeta` in each checkout and names
//! the artifact when the two digests disagree.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels below the root")
        .to_path_buf()
}

fn script() -> PathBuf {
    repo_root().join("scripts/identity-probe.py")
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

/// A stand-in smelt whose recorded keys are identical across checkouts but
/// whose `.rmeta` bytes embed the checkout name — the leak the probe must
/// catch.
const FAKE_SMELT: &str = r#"#!/bin/sh
name=$(basename "$PWD")
case "$1" in
  build)
    mkdir -p "$PWD/target/smelt/out"
    printf 'rmeta of %s\n' "$name" > "$PWD/target/smelt/out/libliba.rmeta"
    printf '{"command":"build","units":[{"package":"liba","name":"liba","output_key":"stable-output"}]}\n'
    ;;
  why)
    printf '{"command":"why","units":[{"package":"liba","name":"liba","unit_key":"stable-unit"}]}\n'
    ;;
  *)
    exit 2
    ;;
esac
"#;

#[test]
fn a_path_bearing_rmeta_fails_the_probe_and_is_named() {
    let root = std::env::temp_dir().join(format!("smelt-w103-fake-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let project = root.join("project");
    copy_tree(
        &repo_root().join("crates/smelt/fixtures/two_crate"),
        &project,
    );
    let fake = root.join("smelt");
    fs::write(&fake, FAKE_SMELT).expect("the fake smelt is written");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))
        .expect("the fake smelt is executable");
    let output = Command::new("python3")
        .arg(script())
        .arg("--project")
        .arg(&project)
        .arg("--smelt-bin")
        .arg(&fake)
        .output()
        .expect("python3 runs the identity probe");
    let stdout = String::from_utf8(output.stdout).expect("the table is UTF-8");
    assert_eq!(
        output.status.code(),
        Some(1),
        "path-bearing metadata fails the probe: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("artifact:rmeta:libliba.rmeta"),
        "the report names the offending artifact: {stdout}"
    );
    let _ = fs::remove_dir_all(&root);
}
