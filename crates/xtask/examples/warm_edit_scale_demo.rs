//! The W39 warm-edit scale-up demo (§5 Phase P8): walks the S1 seam —
//! the same leaf edit measured through BOTH variants, the stock path and
//! the plugin path (the dylib located through the CLI's locator, the
//! plugin's fallback/identity records as the plugin-run evidence), with
//! the §4.3 protocol fields and the INV-12 tuples printed per row.
//!
//! Run: `cargo run -p xtask --example warm_edit_scale_demo`

// The load-bearing `extern crate` block every target that links
// `smelt-driver` needs.
#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use xtask::bounds::{
    WarmEditOpts, ensure_driver, ensure_plugin, plugin_ran_evidence, probe_warm_edit,
};
use xtask::corpus::{CorpusSpec, Package, generate, write};

/// The plan's own seed (main.rs's `DEFAULT_SEED`, the bytes of SMELT).
const PLAN_SEED: u64 = 0x0053_4D45_4C54;

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf();
    let driver = ensure_driver(&root).expect("the driver builds");
    let plugin = ensure_plugin(&root).expect("the plugin dylib builds");
    println!(
        "seam: the driver at {}, the plugin dylib at {}",
        driver.display(),
        plugin.display()
    );

    // One corpus, two stores: the stock variant and the plugin variant
    // each need their own cold build (the probe refuses an already-built
    // corpus — the premise every warm cycle stands on).
    for (variant, tag) in [("stock", "stock"), ("plugin", "plugin")] {
        let dir = std::env::temp_dir().join(format!("smelt-demo-wes-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let spec = CorpusSpec::new(4, 400, 1, PLAN_SEED).expect("the spec is valid");
        write(&generate(&spec), &dir).expect("the corpus writes");
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(&dir)
            .status()
            .expect("the lockfile resolves");
        assert!(status.success(), "the corpus lockfile resolves");
        let leaf = Package::dag(&spec)
            .last()
            .expect("the corpus has a leaf")
            .name
            .clone();
        let reading = probe_warm_edit(&WarmEditOpts {
            flags: Vec::new(),
            leaf_path: None,
            resident: false,
            root: dir.clone(),
            leaf: leaf.clone(),
            driver: Some(driver.clone()),
            workers: 1,
            warmups: 1,
            reps: 2,
            corpus: "CORPUS-4-CHAIN".to_owned(),
            plugin: (variant == "plugin").then(|| plugin.clone()),
        })
        .unwrap_or_else(|error| panic!("the {variant} warm path measures: {error}"));
        println!(
            "{variant}: p50 {} µs / p99 {} µs over {} reps ({} warmups discarded, {} unit \
             rebuilt of {}) — {}",
            reading.p50_us,
            reading.p99_us,
            reading.reps,
            reading.warmups_discarded,
            reading.units_rebuilt,
            reading.units_total,
            reading.command
        );
        if variant == "plugin" {
            let dir_display = dir.display();
            let evidence = plugin_ran_evidence(&dir, &leaf).expect("the plugin ran");
            println!(
                "plugin-run evidence in {dir_display}/target/smelt/fallbacks.cas: {:?} — \
                 a plugin:None row relabeled \"plugin\" is forbidden (§5 W39 S1)",
                evidence.kinds
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
