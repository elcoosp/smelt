//! The W45 plugin warm-speed demo (§5 Phase P9): walks the resident warm
//! path's S1–S4 seam — one corpus, the plugin-path warm-edit measured
//! BOTH ways (the one-shot `run_build` edge per cycle: the honest BEFORE;
//! the resident `BuildSession` warm path: the open store + the live pool
//! reused), the per-cycle isolated walls with the phase breakdown and the
//! plugin's own evidence deltas printed per row, the Forge coverage
//! clause, and the INV-12 tuple per reading.
//!
//! Run: `cargo run -p xtask --example plugin_warm_speed_demo`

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
use std::path::{Path, PathBuf};
use std::process::Command;

use xtask::bounds::{WarmEditOpts, ensure_driver, ensure_plugin, probe_warm_edit};
use xtask::corpus::{CorpusSpec, Package, generate, write};

/// The plan's own seed (main.rs's `DEFAULT_SEED`, the bytes of SMELT).
const PLAN_SEED: u64 = 0x0053_4D45_4C54;

/// The workspace root.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf()
}

/// A chain-shaped corpus (fanin 1): the warm-edit shape whose steady warm
/// cycle rebuilds exactly the leaf.
fn chain_corpus(dir: &std::path::Path) -> Vec<String> {
    let spec = CorpusSpec::new(4, 400, 1, PLAN_SEED).expect("the spec is valid");
    let files = generate(&spec);
    write(&files, dir).expect("the corpus writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the corpus lockfile resolves");
    Package::dag(&spec)
        .into_iter()
        .map(|package| package.name)
        .collect()
}

/// Print one reading's per-cycle rows: the isolated wall, the phase
/// breakdown's headline rows, and the plugin's own evidence delta.
fn print_reading(label: &str, reading: &xtask::bounds::CorpusReading) {
    println!(
        "{label}: p50 {} µs / p99 {} µs over {} reps",
        reading.p50_us, reading.p99_us, reading.reps
    );
    println!("  command: {}", reading.command);
    for cycle in &reading.cycles {
        let store_open = cycle.phases.iter().find(|row| row.phase == "store_open");
        let spawn = cycle.phases.iter().find(|row| row.phase == "worker_spawn");
        let session = cycle.phases.iter().find(|row| row.phase == "session_wall");
        println!(
            "  cycle {}: {} µs, {} unit rebuilt; store_open {} µs, worker_spawn {} µs, \
             session_wall {} µs",
            cycle.cycle,
            cycle.wall_us,
            cycle.units_rebuilt,
            store_open.map_or(0, |row| row.us),
            spawn.map_or(0, |row| row.us),
            session.map_or(0, |row| row.us),
        );
        if let Some(evidence) = &cycle.plugin {
            println!(
                "    plugin: ingots+{}, fallback+{}, metadata serves {}",
                evidence.ingots_added,
                u64::from(evidence.fallback_added),
                evidence.metadata_serves,
            );
        }
    }
    if let Some(clause) = &reading.forge_coverage {
        println!("  coverage: {clause}");
    }
}

fn main() {
    let plugin_dylib = ensure_plugin(&workspace_root()).expect("the plugin dylib builds");
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");

    // The BEFORE: the one-shot path — the whole `run_build` edge per
    // cycle (the store re-open + the pool re-spawn the plan line names).
    let before_dir =
        std::env::temp_dir().join(format!("smelt-demo-pws-before-{}", std::process::id()));
    let _ = fs::remove_dir_all(&before_dir);
    let members = chain_corpus(&before_dir);
    let leaf = members.last().expect("the corpus has a leaf").clone();
    let before = probe_warm_edit(&WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: false,
        root: before_dir.clone(),
        leaf: leaf.clone(),
        driver: Some(driver.clone()),
        workers: 1,
        warmups: 2,
        reps: 3,
        corpus: "CORPUS-4-CHAIN".to_owned(),
        plugin: Some(plugin_dylib.clone()),
    })
    .expect("the one-shot plugin warm path measures");
    print_reading("BEFORE (one-shot per-cycle re-open)", &before);

    // The AFTER: the resident warm path — one `BuildSession`, the open
    // store + live pool reused across cycles (no per-cycle re-open).
    let after_dir =
        std::env::temp_dir().join(format!("smelt-demo-pws-after-{}", std::process::id()));
    let _ = fs::remove_dir_all(&after_dir);
    let members = chain_corpus(&after_dir);
    let leaf = members.last().expect("the corpus has a leaf").clone();
    let after = probe_warm_edit(&WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: true,
        root: after_dir.clone(),
        leaf,
        driver: Some(driver),
        workers: 1,
        warmups: 2,
        reps: 3,
        corpus: "CORPUS-4-CHAIN".to_owned(),
        plugin: Some(plugin_dylib),
    })
    .expect("the resident plugin warm path measures");
    print_reading("AFTER (resident warm path)", &after);

    let _ = fs::remove_dir_all(&before_dir);
    let _ = fs::remove_dir_all(&after_dir);
}
