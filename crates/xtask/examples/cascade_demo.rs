//! The corpus-tier cascade demo (§5 W31 slice b): §4.1's "50-crate
//! cascade" row over the real driver, end to end.
//!
//! The demo generates a small buildable corpus (the plan's layered-DAG
//! shape), derives its DAG roots, builds it cold through the real
//! `smelt-driver` workers, then runs [`probe_cascade`] — one root body
//! edit that reaches every unit, warmups discarded, measured reps timed —
//! and prints the row the `bounds --cascade` command records.
//!
//! Run: `cargo run -p xtask --example cascade_demo`

// The load-bearing `extern crate` block every target that links
// `smelt-driver` needs: the driver drives the pinned nightly's
// `rustc_private` libraries, and the linkage must reach every final
// binary the crate graph produces.
#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::Path;
use std::process::Command;

use xtask::bounds::{
    CORPUS_REPS, CORPUS_WARMUPS, CascadeOpts, corpus_roots, ensure_driver, probe_cascade,
};
use xtask::corpus::{CorpusSpec, generate, write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let spec = CorpusSpec::new(6, 200, 3, 0x0053_4D45_4C54)?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf();
    let dir = std::env::temp_dir().join(format!("smelt-demo-cascade-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    write(&generate(&spec), &dir)?;
    let lock = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()?;
    assert!(lock.success(), "the corpus lockfile resolves");
    let touched = corpus_roots(&dir)?;
    println!(
        "cascade corpus: {} crates, roots {touched:?}, protocol {} warmups + {} reps",
        spec.crates, CORPUS_WARMUPS, CORPUS_REPS
    );
    let driver = ensure_driver(&workspace)?;
    let opts = CascadeOpts {
        root: dir.clone(),
        touched,
        driver: Some(driver),
        workers: 1,
        warmups: 1,
        reps: 2,
        corpus: format!("CORPUS-{}-DEMO", spec.crates),
    };
    let reading = probe_cascade(&opts)?;
    println!(
        "cascade: p50 {} µs / p99 {} µs ({} reps, {} warmups discarded, {}/{} units rebuilt) — {}",
        reading.p50_us,
        reading.p99_us,
        reading.reps,
        reading.warmups_discarded,
        reading.units_rebuilt,
        reading.units_total,
        reading.command
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
