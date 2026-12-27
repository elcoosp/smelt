//! W104 acceptance: the same tree from two roots records the same keys
//! through the real CLI.
//!
//! W102 remaps the checkout path out of every unit compile; this pins the
//! property from the outside: two copies of the two-crate fixture at
//! different depths build to identical `output_key`s through `smelt
//! build --json`, and their `.rmeta` artifacts are byte-identical.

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

use smelt::json::JsonValue;

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w104-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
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

fn build_keys(project: &Path) -> Vec<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .args(["build", "--json"])
        .current_dir(project)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "smelt build --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let value = JsonValue::parse(text.trim()).expect("the build emits one JSON object");
    value
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units is an array")
        .iter()
        .map(|unit| {
            unit.get("output_key")
                .and_then(JsonValue::as_str)
                .expect("a unit names its output key")
                .to_owned()
        })
        .collect()
}

#[test]
fn two_roots_record_the_same_output_keys_and_metadata_bytes() {
    let dir = scratch("roots");
    let shallow = dir.join("a/proj");
    let deep = dir.join("deeper/nested/second-checkout-long-name/proj");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, &shallow);
    copy_tree(&fixture, &deep);

    let shallow_keys = build_keys(&shallow);
    let deep_keys = build_keys(&deep);
    assert_eq!(shallow_keys.len(), 2, "both fixture units report");
    assert_eq!(
        shallow_keys, deep_keys,
        "the two roots record the same keys"
    );

    for artifact in ["libliba.rmeta", "liblibb.rmeta"] {
        let left = fs::read(shallow.join("target/smelt/out").join(artifact)).unwrap();
        let right = fs::read(deep.join("target/smelt/out").join(artifact)).unwrap();
        assert!(
            left == right,
            "{artifact} is byte-identical across roots (the path remap holds)"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
