//! The §2.3.6 two-phase scheduler demo (W14): one real build of the
//! §4.3 2-crate fixture through the pool, the FE/CG trace printed node by
//! node, and the plan's edge audit over the observed reality.
//!
//! Run: `cargo run -p smelt-driver --example sched_demo` — the driver and
//! plugin binaries are located beside the example's own target dir, so a
//! `cargo build -p smelt-driver -p smelt-codegen` first makes the FE
//! attempts (the plugin path) real; without the dylib the same flow runs
//! in the no-plugin joint mode and the trace says so.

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
use smelt_driver::BuildRequest;

fn copy_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("crates/smelt/fixtures/two_crate");
    let dir = std::env::temp_dir().join(format!(
        "smelt-driver-sched-demo-{}",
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
        "smelt-driver sched demo — §2.3.6 two-phase FE/CG scheduler over the two-crate fixture \
         ({})",
        dir.display()
    );
    let report = smelt_driver::run_build(&request).expect("the demo build succeeds");
    println!(
        "generation {} committed (already built: {})",
        report.generation, report.already_built
    );
    for unit in &report.units {
        println!(
            "  {}::{} — {} [{}]",
            unit.package,
            unit.name,
            unit.rlib.display(),
            if unit.rebuilt { "rebuilt" } else { "reused" }
        );
    }
    println!("trace (§2.3.6: FE gates on metadata, never on CG):");
    for run in &report.trace.runs {
        println!(
            "  {:>4} µs → {:>4} µs  {} {}::{} on {:?}{}{}",
            run.start_us,
            run.commit_us,
            match run.phase {
                Phase::Fe => "FE",
                Phase::Cg => "CG",
            },
            run.package,
            run.name,
            run.class,
            if run.dispatched {
                ""
            } else {
                " (reuse-resolved)"
            },
            if run.joint {
                " (joint stock session)"
            } else {
                ""
            },
        );
    }
    let audit = report.trace.audit();
    println!(
        "audit: {} violations, {} A.CG ∥ B.FE overlaps (§2.3.6's edge rule)",
        audit.violations.len(),
        audit.overlaps.len()
    );
    for violation in &audit.violations {
        println!("  violation: {violation:?}");
    }
    for (dep, unit) in &audit.overlaps {
        println!(
            "  overlap: the dependency at position {dep} ran CG while the dependent at \
                  position {unit} ran FE"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
