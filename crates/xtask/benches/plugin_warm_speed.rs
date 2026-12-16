//! The W45 plugin warm-speed bench (§5 Phase P9): the plugin-path
//! warm-edit per-cycle wall in isolation — the BEFORE (the one-shot
//! `run_build` edge per cycle: the store re-open + the pool re-spawn the
//! plan line root-caused) against the AFTER (the resident `BuildSession`
//! warm path: the open store + the live pool reused), both through the
//! real loaded dylib, with the per-cycle rows and the Forge coverage
//! printed per row. The dev-class numbers print with the INV-12 tuple
//! and gate nothing (§4.3/INV-12).
//!
//! Run with `cargo test --benches` (the honest drive is asserted) or
//! `cargo bench -p xtask --bench plugin_warm_speed`.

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
use std::time::Instant;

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

/// One plugin-path probe at dev scale over its own corpus copy.
fn plugin_probe(
    root: &Path,
    leaf: &str,
    resident: bool,
    corpus: &str,
) -> xtask::bounds::CorpusReading {
    let plugin_dylib = ensure_plugin(&workspace_root()).expect("the plugin dylib builds");
    probe_warm_edit(&WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident,
        root: root.to_path_buf(),
        leaf: leaf.to_owned(),
        driver: Some(ensure_driver(&workspace_root()).expect("the driver builds")),
        workers: 1,
        warmups: 2,
        reps: 3,
        corpus: corpus.to_owned(),
        plugin: Some(plugin_dylib),
    })
    .expect("the plugin warm path is reuse-clean")
}

/// One cycle line: the isolated per-cycle wall and its plugin evidence.
fn cycle_line(reading: &xtask::bounds::CorpusReading) -> String {
    reading
        .cycles
        .iter()
        .map(|cycle| {
            format!(
                "c{} {} µs ({}u, ingots+{}, fallback+{})",
                cycle.cycle,
                cycle.wall_us,
                cycle.units_rebuilt,
                cycle
                    .plugin
                    .as_ref()
                    .map_or(0, |evidence| evidence.ingots_added),
                u64::from(
                    cycle
                        .plugin
                        .as_ref()
                        .is_some_and(|evidence| evidence.fallback_added)
                ),
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn main() {
    let root = workspace_root();
    let _ = &root;

    // The BEFORE: the one-shot path — the whole `run_build` edge per
    // cycle (the store re-open + the pool re-spawn the plan line names).
    let before_dir =
        std::env::temp_dir().join(format!("smelt-bench-pws-before-{}", std::process::id()));
    let _ = fs::remove_dir_all(&before_dir);
    let members = chain_corpus(&before_dir);
    let leaf = members.last().expect("the corpus has a leaf").clone();
    let started = Instant::now();
    let before = plugin_probe(&before_dir, &leaf, false, "CORPUS-4-CHAIN");
    let before_wall = started.elapsed();

    // The AFTER: the resident warm path — one `BuildSession`, the open
    // store + live pool reused across cycles (no per-cycle re-open).
    let after_dir =
        std::env::temp_dir().join(format!("smelt-bench-pws-after-{}", std::process::id()));
    let _ = fs::remove_dir_all(&after_dir);
    let members = chain_corpus(&after_dir);
    let leaf = members.last().expect("the corpus has a leaf").clone();
    let started = Instant::now();
    let after = plugin_probe(&after_dir, &leaf, true, "CORPUS-4-CHAIN");
    let after_wall = started.elapsed();

    let delta = before.p50_us.saturating_sub(after.p50_us);
    let pct = match before.p50_us.checked_div(delta) {
        Some(divisor) if divisor > 0 => delta * 100 / before.p50_us,
        _ => 0,
    };
    println!("W45 plugin warm-speed rows (dev class, INV-12):");
    println!(
        "  BEFORE (one-shot) p50 {} µs / p99 {} µs over {} reps — whole probe {} µs",
        before.p50_us,
        before.p99_us,
        before.reps,
        before_wall.as_micros()
    );
    println!("    cycles: {}", cycle_line(&before));
    println!(
        "  AFTER (resident)  p50 {} µs / p99 {} µs over {} reps — whole probe {} µs",
        after.p50_us,
        after.p99_us,
        after.reps,
        after_wall.as_micros()
    );
    println!("    cycles: {}", cycle_line(&after));
    println!(
        "  delta p50 {delta} µs ({pct} %); coverage: {:?}",
        after.forge_coverage
    );
    println!("  BEFORE command: {}", before.command);
    println!("  AFTER  command: {}", after.command);
    let _ = fs::remove_dir_all(&before_dir);
    let _ = fs::remove_dir_all(&after_dir);
}
