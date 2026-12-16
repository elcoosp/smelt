//! The corpus-tier warm-edit demo (§5 W31 slice a): the §4.3 protocol
//! over the real driver, end to end.
//!
//! The demo generates a small buildable corpus (the plan's warm-edit
//! shape: a layered DAG whose leaf one body edit reaches), builds it
//! cold through the real `smelt-driver` workers, then runs
//! [`probe_warm_edit`] — warmup cycles discarded, measured reps timed,
//! INV-04's unit granularity asserted — and prints the row the
//! `bounds --warm-edit` command records. It also prints the §4.3
//! CORPUS-RG pin and the not-runnable ruling its real workspace carries.
//!
//! Run: `cargo run -p xtask --example warm_edit_demo`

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
    CORPUS_REPS, CORPUS_WARMUPS, WarmEditOpts, corpus_closure_ruling, ensure_driver,
    probe_warm_edit,
};
use xtask::corpus::{CorpusSpec, Package, generate, rg_source, write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The §4.3 CORPUS-RG pin and its W36 ruling: the closure resolution is
    // real — every registry row the lock pins resolves against the local
    // cargo registry cache, `resolved` with the named boundaries, or the
    // precise refusing package/version. The demo shows the refusal shape
    // on a probe pin the cache cannot answer.
    let source = rg_source();
    println!(
        "CORPUS-RG: {} @ {} (fetched via {})",
        source.url, source.pin, source.fetch_ref
    );
    let probe_dir = std::env::temp_dir().join(format!("smelt-demo-closure-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&probe_dir);
    std::fs::create_dir_all(&probe_dir)?;
    std::fs::write(
        probe_dir.join("Cargo.lock"),
        "\n[[package]]\nname = \"smelt-closure-probe\"\nversion = \"9.9.9\"\nsource = \
         \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )?;
    let ruled = corpus_closure_ruling(&probe_dir)?;
    println!(
        "closure ruling (probe pin 9.9.9): {} — {}",
        ruled.verdict, ruled.reason
    );
    let _ = std::fs::remove_dir_all(&probe_dir);

    // The warm-edit corpus: the plan's shape, sized for a demo (the
    // command's default is the same probe at the plan's scale).
    let spec = CorpusSpec::new(6, 200, 1, 0x0053_4D45_4C54)?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf();
    let dir = std::env::temp_dir().join(format!("smelt-demo-warm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    write(&generate(&spec), &dir)?;
    let lock = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()?;
    assert!(lock.success(), "the corpus lockfile resolves");
    let driver = ensure_driver(&workspace)?;
    let leaf = Package::dag(&spec)
        .last()
        .expect("the corpus has a leaf")
        .name
        .clone();
    println!(
        "warm-edit corpus: {} crates, leaf {leaf}, protocol {} warmups + {} reps",
        spec.crates, CORPUS_WARMUPS, CORPUS_REPS
    );
    let opts = WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: false,
        root: dir.clone(),
        leaf,
        driver: Some(driver),
        workers: 1,
        warmups: 3,
        reps: 2,
        corpus: format!("CORPUS-{}-DEMO", spec.crates),
        plugin: None,
    };
    match probe_warm_edit(&opts) {
        Ok(reading) => println!(
            "warm edit: p50 {} µs / p99 {} µs ({} reps, {} warmups discarded, {} unit rebuilt) — {}",
            reading.p50_us,
            reading.p99_us,
            reading.reps,
            reading.warmups_discarded,
            reading.units_rebuilt,
            reading.command
        ),
        Err(error) => println!(
            "warm edit refused (the W09 fold transient persists here): {error}\n\
             the row lands once the reuse fold converges under edits — see the PR body"
        ),
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
