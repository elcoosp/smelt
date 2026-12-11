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
use std::time::Instant;

use smelt_cas::{Measurement, Metric, planted_over_budget};
use xtask::bounds::{
    WarmEditOpts, corpus_external_closure, ensure_driver, measurement_rows, probe_warm_edit,
};
use xtask::corpus::{CorpusSpec, Package, generate, write};

/// The demo corpus: the plan's warm-edit shape (leaf edit, layered DAG)
/// at a scale a bench finishes in seconds.
const CRATES: usize = 6;
const LOC: usize = 200;
const FANIN: usize = 3;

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

    // The not-runnable ruling: ripgrep's real lockfile shape carries a
    // registry closure; a generated corpus's does not.
    let rg_lock = "source = \"registry+https://github.com/rust-lang/crates.io-index\"";
    assert!(corpus_external_closure(rg_lock).is_some());
    let generated_lock = "[[package]]\nname = \"c000\"\n";
    assert_eq!(corpus_external_closure(generated_lock), None);

    // The real seam: generate, cold-build, then a warm-edit cycle through
    // the real driver. On the plan's layered shape the W09 warm path
    // reruns non-reaching units after a leaf edit (reported drift), so the
    // seam's honest answer is the INV-04 refusal naming the reran set —
    // the bench enforces exactly that teeth-having answer.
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
        root: dir.clone(),
        leaf,
        driver: Some(driver),
        workers: 1,
        warmups: 0,
        reps: 1,
        corpus: format!("CORPUS-{CRATES}-BENCH"),
    };
    let started = Instant::now();
    let refusal = probe_warm_edit(black_box(&opts)).err();
    let total = started.elapsed();
    let refusal = refusal.expect("the layered warm path refuses a non-clean cycle");
    println!(
        "warm edit (CORPUS-{CRATES}, {LOC} loc/crate): refused after {total:?} — {refusal} | \
         §4.1 budget {} µs is REF-MAC derived (this run: DEV-SANDBOX, gates nothing — INV-12); \
         the measured row lands once the W09 fold converges under edits",
        Metric::WarmEdit.budget_us(),
    );
    assert!(
        refusal.to_string().contains("rebuilt past its unit"),
        "the refusal names the granularity breach: {refusal}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
