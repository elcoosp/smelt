//! The W39 ref-kit demo (§5 Phase P8): walks the one-command measurement
//! kit's surface — the runner-class detection (the claim is the host's,
//! never the caller's), the battery's legs, the bundle it writes, and the
//! one Mac command the kit exists for. The demo runs a dev-sized battery
//! (the benches leg skipped): its numbers are dev-class and gate nothing.
//!
//! Run: `cargo run -p xtask --example ref_kit_demo`

// The load-bearing `extern crate` block every target that links
// `smelt-driver` needs.
#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::PathBuf;

use xtask::refkit::{RefKitOpts, run_ref_kit, runner_class_of};

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf();
    let detected = runner_class_of(std::env::consts::OS, std::env::consts::ARCH);
    println!(
        "runner class detected: {} ({}, {}) — REF-MAC is the reference macOS arm64 host's, \
         never a dev-class runner's claim",
        detected.label(),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let out = std::env::temp_dir().join(format!("smelt-demo-refkit-{}", std::process::id()));
    let opts = RefKitOpts {
        root: root.clone(),
        out: out.clone(),
        crates: 3,
        loc: 300,
        warmups: 0,
        reps: 1,
        benches: false,
    };
    let report = run_ref_kit(&opts).expect("the kit runs end to end");
    println!(
        "bundle: {}/ref-kit.json (INV-12 header: commit {}, corpus {})",
        out.display(),
        report.commit,
        report.corpus
    );
    for leg in &report.legs {
        println!("leg {}: {} — {}", leg.name, leg.status.label(), leg.detail);
    }
    println!("the maintainer's one Mac command: {}", report.mac_command);
    let _ = std::fs::remove_dir_all(&out);
}
