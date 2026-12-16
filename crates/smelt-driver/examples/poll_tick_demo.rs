//! The §2.3.6 FE-boundary poll-latency demo (W39 S3): the same real
//! build as `sched_demo`, with the W39 instrumentation's row — the
//! microseconds between the `.rmeta` file's last write (the FE session's
//! end) and the coordinator's mid-flight metadata commit, the latency
//! the 2 ms [`POLL_TICK`] cadence induces before a dependent may gate on
//! the metadata (§2.3.6). The content-key stability probe (the W38 torn-
//! metadata fix) commits only when the bytes repeat across two polls;
//! the row summarizes the commits it gated.
//!
//! Run: `cargo run -p smelt-driver --example poll_tick_demo`
//!
//! [`POLL_TICK`]: smelt_driver::poll_tick_ms

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`):
// the example links the rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::{Path, PathBuf};

use smelt_cas::Phase;
use smelt_driver::{BuildRequest, PollBoundary};

fn copy_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("crates/smelt/fixtures/two_crate");
    let dir = std::env::temp_dir().join(format!(
        "smelt-driver-poll-demo-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0_u128, |d| d.as_nanos())
    ));
    copy_tree(&fixture, &dir);
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the demo dir creates");
    for entry in std::fs::read_dir(from).expect("the fixture reads") {
        let entry = entry.expect("the fixture entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the entry type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("the fixture file copies");
        }
    }
}

fn main() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf();
    let dir = copy_fixture(&root);
    let request = BuildRequest {
        root: dir.clone(),
        workers: 2,
        driver: None,
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    println!(
        "smelt-driver poll demo — the FE-boundary commit latency against the {} ms poll cadence \
         (§2.3.6), over the two-crate fixture ({})",
        smelt_driver::poll_tick_ms(),
        dir.display()
    );
    let report = smelt_driver::run_build(&request).expect("the demo build succeeds");
    for commit in &report.trace.poll_commits {
        println!(
            "  commit {:>4} µs after the .rmeta's last write — {} {}::{} [{}]",
            commit.latency_us,
            match commit.boundary {
                PollBoundary::Poll => "mid-flight (the stability probe's path)",
                PollBoundary::Harvest => "at the outcome harvest",
            },
            commit.package,
            commit.name,
            if report
                .units
                .get(commit.unit)
                .is_some_and(|unit| unit.rebuilt)
            {
                "rebuilt"
            } else {
                "reused"
            },
        );
    }
    match smelt_driver::poll_latency_row(&report.trace) {
        Some(row) => println!(
            "poll row: p50 {} µs / p99 {} µs over {} mid-flight commits ({} outcome-harvest \
             commits) — cadence-induced latency the W39 decision measured; dev-class, gates \
             nothing",
            row.p50_us, row.p99_us, row.samples, row.harvest_commits,
        ),
        None => println!(
            "poll row: no mid-flight commit — every FE resolved at its outcome harvest, so the \
             cadence never gated a dependent on this build"
        ),
    }
    for run in &report.trace.runs {
        println!(
            "  trace: {:>4} µs → {:>4} µs  {} {}::{}",
            run.start_us,
            run.commit_us,
            match run.phase {
                Phase::Fe => "FE",
                Phase::Cg => "CG",
            },
            run.package,
            run.name,
        );
    }
    let audit = report.trace.audit();
    println!(
        "audit: {} violations (the content-key stability control stays green)",
        audit.violations.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
