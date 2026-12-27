//! W102 acceptance: the compiled metadata is path-independent.
//!
//! rustc embeds the absolute source paths of a crate in the metadata's
//! source-file table, so the same tree compiled from two checkouts would
//! hash differently and the `deps` read key (the hash of the dependency's
//! `.rmeta` bytes) would move with the checkout's location (the W87
//! finding). Every unit compile now carries `--remap-path-prefix`, and
//! this test pins the property: two roots, byte-identical artifacts.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_driver::{BuildRequest, run_build};

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-driver-w102-{name}-{}", std::process::id()));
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

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

fn build_root(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
    run_build(&request(dir)).expect("the fixture builds");
}

fn read_artifact(root: &Path, name: &str) -> Vec<u8> {
    fs::read(root.join("target/smelt/out").join(name))
        .unwrap_or_else(|error| panic!("{name} reads under {}: {error}", root.display()))
}

#[test]
fn two_roots_emit_byte_identical_metadata_and_rlibs() {
    let scratch_dir = scratch("roots");
    let shallow = scratch_dir.join("a/proj");
    let deep = scratch_dir.join("deeper/nested/second-checkout-long-name/proj");
    build_root(&shallow);
    build_root(&deep);
    for artifact in [
        "libliba.rmeta",
        "liblibb.rmeta",
        "libliba.rlib",
        "liblibb.rlib",
    ] {
        let left = read_artifact(&shallow, artifact);
        let right = read_artifact(&deep, artifact);
        assert_eq!(
            left.len(),
            right.len(),
            "{artifact} has the same length from both roots"
        );
        assert!(
            left == right,
            "{artifact} is byte-identical from both roots (the path remap holds)"
        );
    }
    let _ = fs::remove_dir_all(&scratch_dir);
}

#[test]
fn the_two_roots_derive_the_same_output_keys() {
    let scratch_dir = scratch("keys");
    let shallow = scratch_dir.join("a/proj");
    let deep = scratch_dir.join("deeper/nested/second-checkout-long-name/proj");
    build_root(&shallow);
    build_root(&deep);
    let left = run_build(&request(&shallow)).expect("the second cycle answers");
    let right = run_build(&request(&deep)).expect("the second cycle answers");
    assert!(
        left.already_built && right.already_built,
        "both second cycles are no-ops"
    );
    let left_keys: Vec<String> = left
        .units
        .iter()
        .map(|u| u.output_key.to_string())
        .collect();
    let right_keys: Vec<String> = right
        .units
        .iter()
        .map(|u| u.output_key.to_string())
        .collect();
    assert_eq!(left_keys, right_keys, "the output keys match across roots");
    let _ = fs::remove_dir_all(&scratch_dir);
}
