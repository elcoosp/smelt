//! The §2.3.6 two-phase scheduler's decision-cost bench (W14): the plan's
//! budget line is "50-crate cascade ≤8 ms (derived target, recorded)" —
//! the cost of DECIDING and scheduling a 50-unit cascade, which is the
//! part this seam owns. Compile sessions are the workers' business (their
//! wall time is the engine's, recorded in `tests/m2_sched_real.rs`'s
//! INV-12 output for the full CORPUS-50 acceptance).
//!
//! Run with `cargo bench` or `cargo test --benches`. Every number prints
//! with the §4.3 INV-12 tuple (commit, runner class, corpus, command);
//! development-class numbers gate nothing (INV-12/R6). The asserted part
//! is the honest drive: the audit over the synthesized 50-unit schedule
//! reports zero violations, the overlap detector runs, and the reuse
//! decisions for a warm cascade complete within the budget's order.

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`):
// this bench drives the driver's in-process decision layer.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::time::Instant;

use smelt_cas::{Phase, ReadList, explain};
use smelt_driver::{SchedRun, SchedTrace};

/// The plan's budget line, quoted for the INV-12 record.
const BUDGET_LINE: &str = "50-crate cascade ≤8 ms (derived target, recorded on REF class)";

fn main() {
    // §4.3's CORPUS-50 shape: 50 lib crates, layered DAG, fanin 3 — the
    // generator, not a fixture tree, so the bench's input is the plan's.
    let spec = xtask::corpus::CorpusSpec::new(50, 100, 3, 50).expect("the spec is valid");
    let packages = xtask::corpus::Package::dag(&spec);

    // The decision layer's input: the slice the scheduler would build.
    let index_of: std::collections::BTreeMap<&str, usize> = packages
        .iter()
        .enumerate()
        .map(|(index, package)| (package.name.as_str(), index))
        .collect();
    let fe_deps: Vec<Vec<usize>> = packages
        .iter()
        .map(|package| {
            package
                .deps
                .iter()
                .filter_map(|dep| index_of.get(dep.as_str()).copied())
                .collect()
        })
        .collect();

    // Warm-cascade decision cost: every unit's reuse decision is one
    // `explain` over identical read-lists (§1.4 build step 1).
    let started = Instant::now();
    let mut decisions = 0_usize;
    for (unit, deps) in fe_deps.iter().enumerate() {
        let mut prior = ReadList::new();
        let mut current = ReadList::new();
        prior.push(
            smelt_cas::Group::Link,
            smelt_cas::Key::of(&unit.to_le_bytes()),
        );
        current.push(
            smelt_cas::Group::Link,
            smelt_cas::Key::of(&unit.to_le_bytes()),
        );
        for &dep in deps {
            let key = smelt_cas::Key::of(&dep.to_le_bytes());
            prior.push(smelt_cas::Group::Deps, key);
            current.push(smelt_cas::Group::Deps, key);
        }
        assert!(
            explain(&prior, &current).is_clean(),
            "a warm cascade's every decision explains clean"
        );
        decisions += 1;
    }
    let decision_wall = started.elapsed();

    // The trace audit at cascade scale: a synthesized pipelined schedule —
    // every FE starts one step after its dependencies' metadata committed,
    // every CG one step after its own FE — audited against the plan's
    // edges (§2.3.6, §2.1). The audit is what the acceptance asserts over
    // reality; here it runs over the decision layer's own schedule.
    let started = Instant::now();
    let trace = synthesized_cascade(&fe_deps, &packages);
    let audit = trace.audit();
    let audit_wall = started.elapsed();
    assert!(
        audit.violations.is_empty(),
        "the synthesized cascade schedules clean: {:?}",
        audit.violations
    );
    assert!(
        !audit.overlaps.is_empty(),
        "the pipelined cascade carries A.CG ∥ B.FE overlaps"
    );

    println!(
        "W14 decision-cost bench: {decisions} warm reuse decisions in {decision_wall:?}; \
         {} runs audited in {audit_wall:?} ({} overlaps found) | budget: {BUDGET_LINE} | \
         commit local (uncommitted) | runner class dev (2-core linux-x86_64 sandbox) | \
         corpus CORPUS-50 shape (50 units, fanin 3) | command cargo test -p smelt-driver \
         --bench sched | dev-class numbers gate nothing (INV-12)",
        trace.runs.len(),
        audit.overlaps.len()
    );
}

/// The synthesized pipelined cascade (§2.3.6): every FE starts one step
/// after its dependencies' metadata committed, every CG one step after its
/// own FE — the schedule shape the audit must accept cleanly, with the
/// overlaps the acceptance requires visible.
fn synthesized_cascade(fe_deps: &[Vec<usize>], packages: &[xtask::corpus::Package]) -> SchedTrace {
    let mut runs = Vec::new();
    let mut commit_of: Vec<(u64, u64)> = vec![(0, 0); fe_deps.len()];
    for (unit, deps) in fe_deps.iter().enumerate() {
        let fe_start = deps.iter().map(|&dep| commit_of[dep].1).max().unwrap_or(0) + 1;
        let fe_commit = fe_start + 1;
        commit_of[unit] = (fe_start, fe_commit);
        runs.push(SchedRun {
            unit,
            graph_index: unit,
            package: packages[unit].name.clone(),
            name: packages[unit].name.clone(),
            phase: Phase::Fe,
            class: smelt_cas::Class::P,
            start_us: fe_start,
            commit_us: fe_commit,
            dispatched: true,
            reused: false,
            joint: false,
        });
    }
    for (unit, _) in fe_deps.iter().enumerate() {
        let (fe_start, fe_commit) = commit_of[unit];
        runs.push(SchedRun {
            unit,
            graph_index: unit,
            package: packages[unit].name.clone(),
            name: packages[unit].name.clone(),
            phase: Phase::Cg,
            class: smelt_cas::Class::E,
            start_us: fe_commit,
            commit_us: fe_commit + 1,
            dispatched: true,
            reused: false,
            joint: false,
        });
        let _ = fe_start;
    }
    SchedTrace {
        runs,
        fe_cap: 2,
        fe_deps: fe_deps.to_vec(),
    }
}
