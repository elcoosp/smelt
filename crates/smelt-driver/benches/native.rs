//! The §3.3 native-object cache bench (W33): one `cc`-shim invocation
//! serves a real `cc` compile on the cold first call and a CAS restore on
//! every later call, so the cold compile and the warm restore measure
//! exactly what a cached native compile pays to re-open its ledger and
//! serve the prior object from the CAS.
//!
//! Run with `cargo bench` or `cargo test --benches`. The plan's §3.3 clause
//! names no explicit budget for the native cache (its budget is the
//! speed-of-light "content-addressed in the same CAS" the store enforces);
//! the asserted part is the honest drive: every call answers `Ok` with the
//! object present, the cold first call invoking the real `cc` and the warm
//! remainder restoring the cached object without re-invoking it. The
//! INV-12 tuple is printed beside the numbers.

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`):
// this bench drives the driver's in-process shim, so it must link the rustc
// sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::time::Instant;

use smelt_driver::ShimRoute;
use smelt_driver::native::{NativeOutcome, ShimExec, ShimRun, route_cc_argv, run_shim};

const CALLS: usize = 6;
const C_SOURCE: &str = "\
#include <stdint.h>\n\
int32_t native_value(void) {\n\
    return 17;\n\
}\n\
";

/// Unwrap the compile arm of a shim answer: the bench's argv is always a
/// compile-to-object invocation, so a passthrough here is a routing bug.
fn native_run(run: ShimRun) -> NativeOutcome {
    match run {
        ShimRun::Native(outcome) => outcome,
        ShimRun::Passthrough(_) => {
            panic!("a compile-to-object argv routes to the §3.3 cache, never passthrough")
        }
    }
}

fn main() {
    let workspace = std::env::temp_dir().join(format!(
        "smelt-bench-native-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = fs::remove_dir_all(&workspace);
    fs::create_dir_all(&workspace).expect("the bench workspace creates");

    // The trivial native source: one C function, its bytes on disk so the
    // shim's `fs::read` resolves against the bench workspace.
    let source_path = workspace.join("src.c");
    fs::write(&source_path, C_SOURCE).expect("the source writes");

    let arena_path = workspace.join("arena.cas");
    let records_path = workspace.join("records.cas");
    let object_path = workspace.join("src.o");

    // The argv a `cc`-crate build dependency would pass: `-c src.c -o src.o
    // -O2 -fPIC`. The shim parses it, keys via `native_key`, and either
    // delegates to the real `cc` (cold) or restores from the CAS (warm).
    let args: Vec<String> = [
        "-c".to_owned(),
        "src.c".to_owned(),
        "-o".to_owned(),
        "src.o".to_owned(),
        "-O2".to_owned(),
        "-fPIC".to_owned(),
    ]
    .to_vec();

    // One resident shim, one invocation per call: the cold call compiles
    // and stores, every later call re-opens its ledger and restores.
    let mut walls = Vec::with_capacity(CALLS);
    for call in 0..CALLS {
        let exec = ShimExec {
            arena_path: &arena_path,
            records_path: &records_path,
            compiler: "cc",
            root: &workspace,
        };
        let start = Instant::now();
        let outcome = native_run(run_shim(&args, &exec).expect("the shim answers"));
        let wall = start.elapsed();
        assert!(object_path.is_file(), "call {call} produced the object");
        assert_eq!(
            outcome.ran,
            call == 0,
            "call {call}: only the cold call compiles"
        );
        walls.push(wall);
    }

    // The routing decision the passthrough arm adds (M2 §3.3 fidelity): the
    // per-call cost of classifying one intercepted argv — a compile routes
    // to the cache, a probe passes through.
    let compile_argv: Vec<String> = args.clone();
    let probe_argv: Vec<String> = vec!["-c".to_owned(), "probe.c".to_owned()];
    let mut route_walls_us = Vec::with_capacity(CALLS);
    for _ in 0..CALLS {
        let start = Instant::now();
        assert!(matches!(
            route_cc_argv(&compile_argv),
            ShimRoute::Compile(_)
        ));
        assert!(matches!(route_cc_argv(&probe_argv), ShimRoute::Passthrough));
        route_walls_us.push(start.elapsed());
    }
    let route_mean: f64 = route_walls_us
        .iter()
        .map(|w| w.as_secs_f64() * 1e6)
        .sum::<f64>()
        / f64::from(u32::try_from(CALLS).unwrap_or(u32::MAX));
    println!(
        "route_mean={route_mean:6.2}µs (runner=development, corpus=bench-native, \
         command=`cargo test -p smelt-driver --bench native`; commit unrecorded — INV-12's \
         REF-class entry is W31's)"
    );

    let cold = walls[0].as_secs_f64() * 1e3;
    let warm: Vec<f64> = walls[1..].iter().map(|w| w.as_secs_f64() * 1e3).collect();
    let warm_total: f64 = warm.iter().sum();
    let warm_len = f64::from(u32::try_from(warm.len().max(1)).unwrap_or(u32::MAX));
    let warm_mean = warm_total / warm_len;
    println!(
        "calls={CALLS} cold={cold:8.2}ms warm_mean={warm_mean:7.2}ms warm_total={warm_total:8.2}ms \
         (runner=development, corpus=bench-native, command=`cargo test -p smelt-driver --bench native`; \
         commit unrecorded — INV-12's REF-class entry is W31's)"
    );
    println!(
        "the plan's §3.3 clause names no explicit native budget; the cold wall is the real cc \
         compile, the warm wall is the CAS restore the cache hit serves without re-invoking cc"
    );

    let _ = fs::remove_dir_all(&workspace);
}
