//! W67 acceptance: real cargo builds through `smelt wrap` as `RUSTC_WRAPPER`.
//!
//! Each test creates a tiny dependency-free cargo project, builds it with
//! `RUSTC_WRAPPER="<smelt> wrap"` and `SMELT_WRAP_DEBUG=1`, then rebuilds
//! after deleting `target/debug` (keeping `target/smelt/wrap-cas`) so cargo
//! has to invoke the wrapper again: the wrapper must serve the cached
//! outputs and print a deterministic hit marker. A second test tampers with a
//! cached file and the stored key and asserts the wrapper misses and repairs
//! the entry instead of serving wrong bytes.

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
use std::process::{Command, Output};

/// One scratch cargo project with a single library.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w67-wrap-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"wrapdemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
    dir
}

/// A shim script that execs `smelt wrap "$@"`: cargo treats `RUSTC_WRAPPER`
/// as a single executable path and does not split it on whitespace.
fn wrapper_shim(root: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let shim = root.join("wrap-shim.sh");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nexec '{}' wrap \"$@\"\n",
            env!("CARGO_BIN_EXE_smelt")
        ),
    )
    .unwrap();
    let mut permissions = fs::metadata(&shim).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&shim, permissions).unwrap();
    shim
}

/// `cargo build` in `root` with `smelt wrap` as the rustc wrapper.
fn build(root: &Path) -> Output {
    Command::new(env!("CARGO"))
        .arg("build")
        .current_dir(root)
        .env("RUSTC_WRAPPER", wrapper_shim(root))
        .env("SMELT_WRAP_DEBUG", "1")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .output()
        .unwrap()
}

/// The single cache entry directory under `target/smelt/wrap-cas`.
fn cache_entry(root: &Path) -> PathBuf {
    let cas = root.join("target/smelt/wrap-cas");
    let entries: Vec<PathBuf> = fs::read_dir(&cas)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("manifest").is_file())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    entries.into_iter().next().unwrap()
}

/// The cached file names listed in an entry's manifest.
fn manifest_names(entry: &Path) -> Vec<String> {
    fs::read_to_string(entry.join("manifest"))
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (hash, name) = line.split_once(' ').unwrap();
            assert_eq!(hash.len(), 64, "{line}");
            name.to_owned()
        })
        .collect()
}

/// Assert cargo succeeded and printed the expected debug markers.
fn assert_build(output: &Output, expect_hit: bool) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "cargo build failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        stderr.contains("smelt-wrap: hit"),
        expect_hit,
        "hit marker mismatch:\n{stderr}"
    );
    if !expect_hit {
        assert!(
            stderr.contains("smelt-wrap: miss"),
            "expected a miss marker:\n{stderr}"
        );
    }
    stderr
}

#[test]
fn cargo_build_replays_from_wrap_cache_after_artifact_deletion() {
    let root = scratch("hit");
    let first = build(&root);
    assert_build(&first, false);
    let entry = cache_entry(&root);
    let names = manifest_names(&entry);
    assert!(
        names.iter().any(|name| name.contains("wrapdemo")),
        "{names:?}"
    );

    fs::remove_dir_all(root.join("target/debug")).unwrap();
    let second = build(&root);
    assert_build(&second, true);
    assert!(root.join("target/debug").is_dir());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tampered_cache_file_and_key_are_misses_and_repair() {
    let root = scratch("tamper");
    assert_build(&build(&root), false);
    let entry = cache_entry(&root);

    let stamped = manifest_names(&entry)
        .into_iter()
        .find(|name| name.contains("wrapdemo"))
        .expect("a cached wrapdemo output");
    let cached = entry.join("files").join(&stamped);
    let original = fs::read(&cached).unwrap();
    let mut corrupted = original.clone();
    corrupted.extend_from_slice(b"corrupted");
    fs::write(&cached, &corrupted).unwrap();

    fs::remove_dir_all(root.join("target/debug")).unwrap();
    let repaired = build(&root);
    assert_build(&repaired, false);
    let entry = cache_entry(&root);
    let repaired_file = entry.join("files").join(&stamped);
    let repaired_bytes = fs::read(&repaired_file).unwrap();
    assert_ne!(
        repaired_bytes, corrupted,
        "the corrupt entry must be replaced"
    );
    assert_ne!(repaired_bytes.len(), corrupted.len());
    let manifest = fs::read_to_string(entry.join("manifest")).unwrap();
    let repaired_hash = blake3::hash(&repaired_bytes).to_hex().to_string();
    assert!(
        manifest.contains(&format!("{repaired_hash} {stamped}")),
        "repaired manifest must record the new hash:\n{manifest}"
    );

    fs::remove_dir_all(root.join("target/debug")).unwrap();
    assert_build(&build(&root), true);

    fs::write(entry.join("key"), "not-the-key\n").unwrap();
    fs::remove_dir_all(root.join("target/debug")).unwrap();
    assert_build(&build(&root), false);

    fs::remove_dir_all(root.join("target/debug")).unwrap();
    assert_build(&build(&root), true);

    let _ = fs::remove_dir_all(&root);
}
