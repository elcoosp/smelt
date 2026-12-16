//! `cascade` bench: the §4.3 corpus-tier cascade seam (§4.1's "50-crate
//! cascade" row), run like every bench in this workspace — it prints its
//! budget against its measurement and asserts the honest drive is clean.
//!
//! The §4.1 row names `~5–8 ms (derived)` — "50×1.5 ms FE / 14 cores, CG
//! overlapped". This bench measures the real seam — a cold build of a
//! generated corpus, then a root-body edit cycle through the real driver
//! that reaches every unit, exactly the probe `xtask bounds --cascade`
//! runs — on a development-class runner. The dev wall it prints carries
//! the full INV-12 tuple and gates nothing (§4.3: dev numbers are
//! recorded, never launch-claiming); what the bench *enforces* is the
//! drive's honesty: the cascade's own granularity (every unit rebuilds —
//! a partial cascade is a refusal, never a number), the §4.3 protocol
//! shape, and the row derivation's blaze rule with its planted control.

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

use std::hint::black_box;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use smelt_cas::{Measurement, Metric};
use xtask::bounds::{CascadeOpts, corpus_roots, ensure_driver, measurement_rows, probe_cascade};
use xtask::corpus::{CorpusSpec, generate, write};

/// The demo corpus: the plan's cascade shape (layered DAG, a root set the
/// whole graph reaches) at a scale a bench finishes in seconds.
const CRATES: usize = 6;
const LOC: usize = 200;
const FANIN: usize = 3;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The row derivation judges by the blaze rule: an at-budget reading is
    // within; one past the blaze limit is over; the row names no §4.2
    // hard gate.
    let honest = vec![Measurement {
        metric: Metric::Cascade50,
        measured_us: Metric::Cascade50.budget_us(),
    }];
    let rows = measurement_rows(&honest);
    let cascade = rows
        .iter()
        .find(|row| row.metric == Metric::Cascade50.label())
        .expect("the cascade row lists");
    assert_eq!(
        cascade.status, "within",
        "the honest at-budget reading is within"
    );
    let over = vec![Measurement {
        metric: Metric::Cascade50,
        measured_us: Metric::Cascade50.limit_us() + 1,
    }];
    let rows = measurement_rows(&over);
    let cascade = rows
        .iter()
        .find(|row| row.metric == Metric::Cascade50.label())
        .expect("the cascade row lists");
    assert_eq!(cascade.status, "over", "a past-limit reading is over");
    assert_eq!(cascade.hard_gate_us, None, "the cascade names no hard gate");

    // The real seam: generate, cold-build, then a root-edit cycle through
    // the real driver — the full-DAG rebuild.
    let spec = CorpusSpec::new(CRATES, LOC, FANIN, 0x0053_4D45_4C54)?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf();
    let dir =
        std::env::temp_dir().join(format!("smelt-xtask-bench-cascade-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    write(&generate(&spec), &dir)?;
    let lock = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()?;
    assert!(lock.success(), "the corpus lockfile resolves");
    let touched = corpus_roots(&dir)?;
    assert!(!touched.is_empty(), "the corpus has roots to touch");
    let driver = ensure_driver(&workspace)?;
    let opts = CascadeOpts {
        root: dir.clone(),
        touched,
        driver: Some(driver),
        workers: 1,
        warmups: 0,
        reps: 1,
        corpus: format!("CORPUS-{CRATES}-BENCH"),
    };
    let started = Instant::now();
    let reading = probe_cascade(black_box(&opts))?;
    let total = started.elapsed();
    let _ = black_box(&reading);
    println!(
        "cascade (CORPUS-{CRATES}, {LOC} loc/crate): p50 {} µs — {}/{} units rebuilt — vs §4.1 \
         budget {} µs (REF-MAC derived; this run: DEV-SANDBOX, gates nothing — INV-12) | probe \
         wall {total:?} | command {}",
        reading.p50_us,
        reading.units_rebuilt,
        reading.units_total,
        Metric::Cascade50.budget_us(),
        reading.command
    );
    assert_eq!(reading.reps, 1, "§4.3 protocol shape recorded");
    assert_eq!(
        reading.units_rebuilt, reading.units_total,
        "the cascade reaches the whole DAG"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
