//! `warm_edit` bench: the §4.3 corpus-tier warm-edit seam, run like every
//! bench in this workspace — it prints its §4.1 budget against its
//! measurement and asserts the honest drive is clean.
//!
//! The §4.1 "Warm 1-line edit" row names `~1.75 ms typical (derived)` with
//! the §4.2 hard gate at 2 ms, and §5 W31's acceptance names CORPUS-RG as
//! its corpus: "warm edit ≤2 ms typical on CORPUS-RG". This bench measures
//! the real seam — a cold build of a generated corpus, then leaf-body
//! edit cycles through the real driver, exactly the probe
//! `xtask bounds --warm-edit` runs — on a development-class runner. The
//! dev wall it prints is recorded with the full INV-12 tuple and gates
//! nothing (§4.3: dev numbers are recorded, never launch-claiming); what
//! the bench *enforces* is the drive's honesty: the §4.3 protocol shape,
//! INV-04's unit granularity (exactly the leaf rebuilds, every cycle),
//! and the row derivation's blaze rule with its planted control.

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

use smelt_cas::{Measurement, Metric, planted_over_budget};
use xtask::bounds::{
    WarmEditOpts, corpus_closure_ruling, ensure_driver, measurement_rows, probe_warm_edit,
};
use xtask::corpus::{CorpusSpec, Package, generate, write};

/// The demo corpus: the plan's warm-edit shape (leaf edit, layered DAG)
/// at a scale a bench finishes in seconds.
const CRATES: usize = 6;
const LOC: usize = 200;
const FANIN: usize = 3;

/// The W36 closure-ruling demo: a probe pin the cache cannot answer
/// refuses naming the package and version; a generated corpus's path-only
/// lock keeps the probe prompt.
fn closure_ruling_demo() -> Result<(), Box<dyn std::error::Error>> {
    let probe_dir =
        std::env::temp_dir().join(format!("smelt-xtask-bench-closure-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&probe_dir);
    std::fs::create_dir_all(&probe_dir)?;
    std::fs::write(
        probe_dir.join("Cargo.lock"),
        "\n[[package]]\nname = \"smelt-closure-probe\"\nversion = \"9.9.9\"\nsource = \
         \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )?;
    let ruled = corpus_closure_ruling(&probe_dir)?;
    assert_eq!(
        ruled.verdict, "not-run",
        "a pin the cache lacks refuses: {}",
        ruled.reason
    );
    assert!(
        ruled.reason.contains("smelt-closure-probe") && ruled.reason.contains("9.9.9"),
        "the refusal names the package and version: {}",
        ruled.reason
    );
    std::fs::write(
        probe_dir.join("Cargo.lock"),
        "\n[[package]]\nname = \"c000\"\nversion = \"0.1.0\"\n",
    )?;
    let ruled = corpus_closure_ruling(&probe_dir)?;
    assert!(
        ruled.reason.contains("no registry closure"),
        "a generated corpus keeps the probe prompt: {}",
        ruled.reason
    );
    let _ = std::fs::remove_dir_all(&probe_dir);
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The row derivation judges by the blaze rule: an at-budget reading is
    // within; one past the blaze limit is over; the cas planted control's
    // overrun carries a WarmEdit violation.
    let honest = vec![Measurement {
        metric: Metric::WarmEdit,
        measured_us: Metric::WarmEdit.budget_us(),
    }];
    let rows = measurement_rows(&honest);
    let warm = rows
        .iter()
        .find(|row| row.metric == Metric::WarmEdit.label())
        .expect("the warm row lists");
    assert_eq!(
        warm.status, "within",
        "the honest at-budget reading is within"
    );
    let planted = planted_over_budget();
    assert!(
        planted.violations.iter().any(|violation| matches!(
            violation,
            smelt_cas::BoundsViolation::OverBudget {
                metric: Metric::WarmEdit,
                ..
            } | smelt_cas::BoundsViolation::HardGate {
                metric: Metric::WarmEdit,
                ..
            }
        )),
        "the planted overrun names the warm row"
    );
    let over = vec![Measurement {
        metric: Metric::WarmEdit,
        measured_us: Metric::WarmEdit.limit_us() + 1,
    }];
    let rows = measurement_rows(&over);
    let warm = rows
        .iter()
        .find(|row| row.metric == Metric::WarmEdit.label())
        .expect("the warm row lists");
    assert_eq!(warm.status, "over", "a past-limit reading is over");

    // The W36 closure ruling is a real resolution attempt: a pin the cache
    // cannot answer refuses naming the package and version; a generated
    // corpus's path-only lock keeps the probe prompt.
    closure_ruling_demo()?;

    // The real seam: generate, cold-build, then a warm-edit cycle through
    // the real driver. The W09 fold transient (the metadata container
    // clobbering a dependency's rlib path, the FE/CG harvest race leaving a
    // different artifact than the one the CAS content-addressed) is
    // root-caused and eliminated — §5's completion note at `06b274c` records
    // the row, and `a_fanin3_warm_edit_rebuilds_exactly_the_leaf` pins the
    // resolved behavior: a leaf edit on the layered shape rebuilds EXACTLY
    // the leaf, so the bench records the row instead of the refusal. INV-04's
    // teeth stay where they belong: the probe's planted control and the W31
    // test's root-edit refusal (`the_probe_rejects_an_edit_that_rebuilds_
    // past_the_leaf`).
    let spec = CorpusSpec::new(CRATES, LOC, FANIN, 0x0053_4D45_4C54)?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf();
    let dir = std::env::temp_dir().join(format!("smelt-xtask-bench-warm-{}", std::process::id()));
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
    let opts = WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: false,
        root: dir.clone(),
        leaf,
        driver: Some(driver),
        workers: 1,
        warmups: 1,
        reps: 1,
        corpus: format!("CORPUS-{CRATES}-BENCH"),
        plugin: None,
    };
    let reading = probe_warm_edit(black_box(&opts))
        .expect("the resolved warm path records the row (§5 completion note, `06b274c`)");
    assert_eq!(
        reading.units_rebuilt, 1,
        "INV-04: only the leaf rebuilds on the layered corpus: {reading:?}"
    );
    assert_eq!(
        reading.warmup_anomalies, 0,
        "no spurious same-layer reds survive the fold-transient fix: {reading:?}"
    );
    assert!(
        reading.p50_us > 0 && reading.p99_us >= reading.p50_us,
        "a real warm build takes time and p99 bounds p50: {reading:?}"
    );
    println!(
        "warm edit (CORPUS-{CRATES}, {LOC} loc/crate): p50 {} µs, p99 {} µs — units_rebuilt {}, \
         warmup_anomalies {} | §4.1 budget {} µs is REF-MAC derived (this run: DEV-class, \
         gates nothing — INV-12); the CORPUS-RG launch row lands at the REF-class gate",
        reading.p50_us,
        reading.p99_us,
        reading.units_rebuilt,
        reading.warmup_anomalies,
        Metric::WarmEdit.budget_us(),
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
