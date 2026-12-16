//! The W49 launch-gate corpus demo (§5 Phase P9): materialize CORPUS-RG
//! through the real `xtask corpus rg` edges, read the receipt back, and
//! rule the registry closure — the seam chain the launch gate's warm-edit
//! measurement stands on.
//!
//! Run it with the workspace's own binary edges (the demo shells the real
//! `cargo run -p xtask -- corpus rg`, never a simulation):
//!
//! ```text
//! cargo run -p xtask --example corpus_rg_demo
//! ```
//!
//! The demo materializes into a scratch dir (unique per process), prints
//! the receipt's verified pin commit and tree key, then rules the closure
//! through the same library surface `xtask bounds --rg-dir` drives —
//! `resolved` when every registry row resolved from the local cargo
//! registry cache (the named boundaries ride the reason), or the precise
//! refusing package.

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

use xtask::bounds::rg_status;
use xtask::corpus::RECEIPT_NAME;

fn main() {
    let out = scratch_dir();
    let _ = fs::remove_dir_all(&out);
    let manifest = workspace_root();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    println!("materializing CORPUS-RG through the real corpus rg edge…");
    let output = Command::new(&cargo)
        .arg("run")
        .args(["-q", "-p", "xtask", "--", "corpus", "rg", "--out"])
        .arg(&out)
        .current_dir(&manifest)
        .output()
        .expect("the cargo edge runs");
    if !output.status.success() {
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        panic!("the corpus rg edge refused");
    }
    print!("{}", String::from_utf8_lossy(&output.stdout));

    let receipt = fs::read_to_string(out.join(RECEIPT_NAME)).expect("the receipt lands");
    println!("receipt: {receipt}");

    println!("ruling the closure through the bounds surface…");
    match rg_status(&out) {
        Ok(status) => {
            println!(
                "corpus {}: commit {} — warm-edit {} ({})",
                status.name, status.commit, status.warm_edit, status.reason
            );
        }
        Err(error) => panic!("the closure ruling failed: {error}"),
    }
    let _ = fs::remove_dir_all(&out);
}

/// A per-process scratch dir under the temp root: the materialization
/// refuses a non-empty target, so every demo run owns its own.
fn scratch_dir() -> PathBuf {
    std::env::temp_dir().join(format!("smelt-corpus-rg-demo-{}", std::process::id()))
}

/// The workspace root, two levels up from this example's own manifest.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("xtask lives two levels under the workspace root")
        .to_path_buf()
}
