//! The §5 W15 row-M2 gate harness demo: the stage registry the
//! `xtask gate g2` command runs, the audit over it, and the why stage's
//! verdict core over a synthesized edit cascade — once honest, once with
//! the planted unexplained rerun the verdict must catch.
//!
//! Run: `cargo run -p xtask --example gate_demo` — everything here is the
//! sans-IO decision layer (the real `cargo test` edges the registry pins
//! are what the gate command itself runs; see `src/gate.rs`).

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

use xtask::gate::{
    GateUnitWhy, STAGES, WhyVerdict, audit_stages, planted_missing_stage,
    planted_unexplained_rerun, render_stages, render_verdict, why_explains_every_rerun,
};

fn main() {
    println!("§5 W15 row-M2 gate harness — the G2 stage registry:");
    print!("{}", render_stages(&STAGES));
    assert_eq!(
        audit_stages(&STAGES),
        xtask::gate::StageAudit::Clean,
        "the shipped registry is the plan's three stages"
    );
    println!("audit: clean — every plan-named stage is registered and bound\n");

    // The honest warm-edit cascade over a small layered DAG: c000 edited
    // (source), its dependents re-read its metadata (deps), the deeper
    // layers reuse. Every rerun explained; every reuse silent.
    let honest = vec![
        GateUnitWhy {
            name: "c000".to_owned(),
            rebuilt: true,
            changed_groups: vec!["source".to_owned()],
        },
        GateUnitWhy {
            name: "c001".to_owned(),
            rebuilt: true,
            changed_groups: vec!["deps".to_owned()],
        },
        GateUnitWhy {
            name: "c002".to_owned(),
            rebuilt: true,
            changed_groups: vec!["deps".to_owned()],
        },
        GateUnitWhy {
            name: "c003".to_owned(),
            rebuilt: false,
            changed_groups: Vec::new(),
        },
    ];
    println!("honest cascade (4 units):");
    println!("{}", render_verdict(&why_explains_every_rerun(&honest)));

    // The plant: one rerun with an empty explanation — the answer `smelt
    // why` must never produce honestly (§3.6 invariant 1). The verdict
    // names it; the harness's planted control proves the check has teeth.
    let planted = planted_unexplained_rerun();
    println!("\nplanted cascade (an unexplained rerun among the answers):");
    let verdict = why_explains_every_rerun(&planted);
    println!("{}", render_verdict(&verdict));
    assert_ne!(verdict, WhyVerdict::Clean, "the plant must be caught");

    // And the audit's own plant: a registry with the why stage dropped —
    // the failure mode a gate harness exists to prevent.
    let dropped = planted_missing_stage();
    println!("\nplanted registry (the why stage silently dropped):");
    match audit_stages(&dropped) {
        xtask::gate::StageAudit::Findings(findings) => {
            for finding in &findings {
                println!("  caught: {finding}");
            }
        }
        xtask::gate::StageAudit::Clean => panic!("the dropped stage must be caught"),
    }
    println!(
        "\n`xtask gate g2` runs the three real edges above and answers the plan's acceptance."
    );
}
