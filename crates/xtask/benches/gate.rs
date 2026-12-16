//! `gate` bench: the §5 W15 gate harness's decision cost at CORPUS-50
//! scale, run like every bench in this workspace — it prints its budget
//! against its measurement and asserts the honest drive is clean.
//!
//! The harness's decision work is the why stage's verdict core: every
//! unit's rerun explanation over a generation's worth of
//! `GateUnitWhy` rows, plus the stage-registry audit the gate command
//! runs before any stage executes. §5 W15 assigns no µs budget of its
//! own (G2's budgets are W12/W14's, already recorded); this bench pins
//! the harness decision cost at the plan's cascade scale (50 units, the
//! §4.3 CORPUS-50 shape) well under the warm-edit budget's order, twice,
//! with the planted unexplained rerun caught both times (§3.7).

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
use std::time::Instant;

use xtask::gate::{
    GateUnitWhy, STAGES, WhyVerdict, audit_stages, planted_unexplained_rerun,
    why_explains_every_rerun,
};

/// The decision budget for one full-corpus verdict pass, recorded for a
/// DEV-SANDBOX runner (INV-12: the label rides every recorded number).
/// The plan's warm-edit budget is ~2 ms *end to end with a compile*; the
/// decision over 50 recorded explanations is the harness's slice of that
/// path and must be orders below it.
const VERDICT_BUDGET_US: u64 = 2_000;

fn main() {
    // The CORPUS-50 shape: the edited root explains by `source`, its
    // layer-1 dependents by `deps`, everything deeper reuses.
    let units: Vec<GateUnitWhy> = (0..50_usize)
        .map(|index| {
            let (rebuilt, changed_groups) = match index {
                0 => (true, vec!["source".to_owned()]),
                1..=3 => (true, vec!["deps".to_owned()]),
                _ => (false, Vec::new()),
            };
            GateUnitWhy {
                name: format!("c{index:03}"),
                rebuilt,
                changed_groups,
            }
        })
        .collect();

    let started = Instant::now();
    let verdict = why_explains_every_rerun(black_box(&units));
    let elapsed = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    println!(
        "gate verdict: 50 recorded explanations in {elapsed} µs (budget {VERDICT_BUDGET_US} µs, §5 W15 why stage at CORPUS-50 scale)"
    );
    assert_eq!(verdict, WhyVerdict::Clean, "the honest cascade is clean");
    assert!(
        elapsed <= VERDICT_BUDGET_US,
        "the verdict stays in budget: {elapsed} µs > {VERDICT_BUDGET_US} µs"
    );

    // A second pass is identical work, identical verdict — the decision
    // core is a pure function of the recorded rows (§1.4: recorded reads,
    // never guessing).
    let started = Instant::now();
    let again = why_explains_every_rerun(black_box(&units));
    let again_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    assert_eq!(again, WhyVerdict::Clean, "the decision is deterministic");
    println!("gate verdict (second pass): {again_us} µs");

    // §3.7: the planted unexplained rerun is caught, and the stage
    // audit's honest input is clean — the harness's two checks both hold
    // under the same bench drive.
    let planted = planted_unexplained_rerun();
    assert_ne!(
        why_explains_every_rerun(black_box(&planted)),
        WhyVerdict::Clean,
        "the planted unexplained rerun is caught"
    );
    assert_eq!(
        audit_stages(black_box(&STAGES)),
        xtask::gate::StageAudit::Clean,
        "the shipped registry is the plan's"
    );
    println!(
        "gate harness bench: verdict + audit clean, plant caught | commit local (uncommitted) | \
         runner class dev (2-core linux-x86_64 sandbox) | corpus CORPUS-50 shape (50 units) | \
         command cargo test -p xtask --bench gate | dev-class numbers gate nothing (INV-12)"
    );
}
