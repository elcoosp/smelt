//! The W39 warm-edit scale-up bench (§5 Phase P8): both §4.1 warm-edit
//! variants over the real driver seam — the stock row (`Metric::WarmEdit`)
//! and the plugin-path row (`Metric::WarmEditPath`, "plugin key + Forge
//! `-O0` emit + publish") — plus the §2.3.6 FE-boundary poll-latency row
//! the W39 decision read. The dev-class numbers print with the INV-12
//! tuple and gate nothing (§4.3/INV-12).
//!
//! Run with `cargo test --benches` (the honest drive is asserted) or
//! `cargo bench -p xtask --bench warm_edit_scale`.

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

use smelt_cas::Metric;
use xtask::bounds::{WarmEditOpts, budget_rows, ensure_driver, ensure_plugin, probe_warm_edit};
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
/// cycle rebuilds exactly the leaf — the same shape `benches/warm_edit.rs`
/// uses, at this bench's own scale.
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

fn main() {
    let root = workspace_root();
    let driver = ensure_driver(&root).expect("the driver builds");
    let plugin_dylib = ensure_plugin(&root).expect("the plugin dylib builds");

    // The stock variant: the §4.1 warm-edit row (Metric::WarmEdit).
    let stock_dir =
        std::env::temp_dir().join(format!("smelt-bench-wes-stock-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stock_dir);
    let members = chain_corpus(&stock_dir);
    let leaf = members.last().expect("the corpus has a leaf").clone();
    let started = Instant::now();
    let stock = probe_warm_edit(&WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: false,
        root: stock_dir.clone(),
        leaf: leaf.clone(),
        driver: Some(driver.clone()),
        workers: 1,
        warmups: 2,
        reps: 3,
        corpus: "CORPUS-4-CHAIN".to_owned(),
        plugin: None,
    })
    .expect("the stock warm path is reuse-clean");
    let stock_wall = started.elapsed();

    // The plugin variant: the §4.1 warm-edit critical-path row
    // (Metric::WarmEditPath) — FE plugin attempt + CG stock
    // re-invocation per warm cycle, the plugin-run evidence in the
    // corpus's own fallbacks store.
    let plugin_dir =
        std::env::temp_dir().join(format!("smelt-bench-wes-plugin-{}", std::process::id()));
    let _ = fs::remove_dir_all(&plugin_dir);
    let members = chain_corpus(&plugin_dir);
    let plugin_leaf = members.last().expect("the corpus has a leaf").clone();
    let started = Instant::now();
    let plugin = probe_warm_edit(&WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: false,
        root: plugin_dir.clone(),
        leaf: plugin_leaf,
        driver: Some(driver),
        workers: 1,
        warmups: 2,
        reps: 3,
        corpus: "CORPUS-4-CHAIN".to_owned(),
        plugin: Some(plugin_dylib.clone()),
    })
    .expect("the plugin warm path is reuse-clean");
    let plugin_wall = started.elapsed();

    let commit = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unknown".to_owned(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        );
    println!(
        "W39 warm-edit scale bench: stock p50 {} µs / p99 {} µs ({} units rebuilt) in \
         {stock_wall:?}; plugin p50 {} µs / p99 {} µs ({} units rebuilt) in {plugin_wall:?} — \
         the §4.1 row ({}) and the plugin-path row ({}) | INV-12 commit {commit} | runner \
         class DEV-SANDBOX (dev-class numbers gate nothing) | corpus CORPUS-4-CHAIN (the dev \
         stand-in for §4.3's CORPUS-50) | command cargo bench -p xtask --bench warm_edit_scale \
         | plugin dylib {} | budgets: {}",
        stock.p50_us,
        stock.p99_us,
        stock.units_rebuilt,
        plugin.p50_us,
        plugin.p99_us,
        plugin.units_rebuilt,
        Metric::WarmEdit.label(),
        Metric::WarmEditPath.label(),
        plugin_dylib.display(),
        budget_rows()
            .iter()
            .filter(|row| row.metric == Metric::WarmEdit.label())
            .chain(
                budget_rows()
                    .iter()
                    .filter(|row| row.metric == Metric::WarmEditPath.label())
            )
            .map(|row| format!("{} ≤ {} µs", row.metric, row.budget_us))
            .collect::<Vec<_>>()
            .join(", "),
    );
    assert_eq!(
        stock.units_rebuilt, 1,
        "INV-04: the stock row rebuilds exactly the leaf"
    );
    assert_eq!(
        plugin.units_rebuilt, 1,
        "INV-04: the plugin row rebuilds exactly the leaf (the plugin path is not a wider path)"
    );

    let _ = fs::remove_dir_all(&stock_dir);
    let _ = fs::remove_dir_all(&plugin_dir);
}
