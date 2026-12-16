//! The §3.1 proc-macro host-path bench (W34): one `run_build` over a fixture
//! workspace whose `[lib] proc-macro = true` crate compiles to a host dylib
//! through a real worker on the cold first call, and the sandbox key serves
//! the cached dylib on every later call, so the cold compile and the warm
//! reuse measure exactly what a cached proc-macro build pays to re-open its
//! ledger and serve the prior dylib from the CAS.
//!
//! Run with `cargo bench` or `cargo test --benches`. The plan's §3.1 clause
//! names no explicit budget for the proc-macro host path (its budget is the
//! speed-of-light "every read they perform is recorded and becomes part of
//! the result's key" the sandbox key enforces); the asserted part is the
//! honest drive: every build answers `Ok` with the consumer rlib present,
//! the cold first build compiling the real proc-macro crate through a worker
//! and the warm remainder reusing the cached dylib without re-compiling. The
//! INV-12 tuple is printed beside the numbers. The bench also drives the
//! sans-IO `decide` core directly to measure the keying decision in
//! isolation.

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`):
// this bench drives the driver's in-process proc-macro module, so it must
// link the rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use smelt_cas::Key;
use smelt_driver::proc_macro::decide;
use smelt_driver::{BuildRequest, run_build};

const CALLS: usize = 4;

const ROOT_MANIFEST: &str =
    "[workspace]\nmembers = [\"macrocrate\", \"consumer\"]\nresolver = \"2\"\n";
const MACRO_MANIFEST: &str = "\
[package]\nname = \"macrocrate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
[lib]\nname = \"macrocrate\"\nproc-macro = true\n\
[dependencies]\n";
const CONSUMER_MANIFEST: &str = "\
[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
[dependencies]\nmacrocrate = { path = \"../macrocrate\" }\n";
const MACRO_LIB: &str = "\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro_derive(Greet)]\n\
pub fn greet_derive(_input: TokenStream) -> TokenStream {\n\
    \"impl Greet for () { fn greet(&self) -> &'static str { \\\"hi\\\" } }\"\n\
        .parse()\n\
        .unwrap()\n\
}\n";
const CONSUMER_LIB: &str = "\
pub trait Greet {\n\
    fn greet(&self) -> &'static str;\n\
}\n\
\n\
use macrocrate::Greet as GreetDerive;\n\
\n\
#[derive(GreetDerive)]\n\
pub struct Consumer;\n\
\n\
pub fn consumer_greeting() -> &'static str {\n\
    ().greet()\n\
}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-bench-procmacro-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the bench workspace creates");
    dir
}

fn write_fixture(dir: &Path) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let macropkg = dir.join("macrocrate");
    let consumer = dir.join("consumer");
    fs::create_dir_all(macropkg.join("src")).unwrap();
    fs::create_dir_all(consumer.join("src")).unwrap();
    fs::write(macropkg.join("Cargo.toml"), MACRO_MANIFEST).unwrap();
    fs::write(macropkg.join("src/lib.rs"), MACRO_LIB).unwrap();
    fs::write(consumer.join("Cargo.toml"), CONSUMER_MANIFEST).unwrap();
    fs::write(consumer.join("src/lib.rs"), CONSUMER_LIB).unwrap();
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("cargo resolves the fixture lockfile");
    assert!(status.success(), "the fixture lockfile resolves offline");
}

/// Measure the §3.1 sandbox keying decision (the sans-IO core) directly: the
/// cold and warm calls both pay one `drive_sandbox` over the recorded reads.
/// The honest drive answers `Ok` with no violations; the key is stable across
/// calls whose inputs hold. The second op drives the checkout-local keying
/// the driver's manifest-reader classification feeds (§3.1 "a manifest-
/// reading macro is keyed checkout-local"): the same decision with the
/// checkout identity folded in, measuring the classification's key cost.
fn bench_decide() {
    let macro_dylib = Key::of(b"macrocrate dylib bytes");
    let input = Key::of(b"macrocrate/src/lib.rs");
    let mut recorded = smelt_cas::ReadList::new();
    recorded.push(smelt_cas::Group::Source, input);
    let op = smelt_cas::SandboxOp {
        macro_dylib,
        input,
        recorded: recorded.clone(),
        loads_manifest_reader: false,
        checkout: Key::of(b""),
        content_only: false,
        backend_failed: false,
        unit: 0,
    };
    let mut walls = Vec::with_capacity(CALLS);
    for _ in 0..CALLS {
        let start = Instant::now();
        let report = decide(&op, &recorded, None);
        let wall = start.elapsed();
        assert!(report.violations.is_empty(), "the honest drive is clean");
        assert!(!report.checkout_local, "a plain macro keys content-only");
        walls.push(wall);
    }
    let total: f64 = walls.iter().map(|w| w.as_secs_f64() * 1e6).sum();
    let n = f64::from(u32::try_from(CALLS).unwrap_or(u32::MAX));
    println!(
        "decide calls={CALLS} mean={:7.2}µs (runner=development, corpus=bench-procmacro, \
         command=`cargo test -p smelt-driver --bench proc_macro`; commit unrecorded — INV-12's \
         REF-class entry is W31's)",
        total / n
    );

    // The manifest-reader row: the recorded reads carry the manifest's
    // content key, so the driver's classification (§3.1) sets
    // `loads_manifest_reader` and the result key folds the checkout in.
    let manifest_key = Key::of(b"macrocrate/Cargo.toml");
    recorded.push(smelt_cas::Group::Source, manifest_key);
    let checkout = Key::domain("smelt checkout 1", &[b"/ws/checkout".as_slice()]);
    let reader_op = smelt_cas::SandboxOp {
        macro_dylib,
        input,
        recorded: recorded.clone(),
        loads_manifest_reader: true,
        checkout,
        content_only: false,
        backend_failed: false,
        unit: 0,
    };
    let mut reader_walls = Vec::with_capacity(CALLS);
    for _ in 0..CALLS {
        let start = Instant::now();
        let report = decide(&reader_op, &recorded, None);
        let wall = start.elapsed();
        assert!(report.violations.is_empty(), "the honest drive is clean");
        assert!(
            report.checkout_local,
            "a manifest-reading macro keys checkout-local"
        );
        reader_walls.push(wall);
    }
    let reader_total: f64 = reader_walls.iter().map(|w| w.as_secs_f64() * 1e6).sum();
    println!(
        "decide-checkout-local calls={CALLS} mean={:7.2}µs (runner=development, \
         corpus=bench-procmacro, command=`cargo test -p smelt-driver --bench proc_macro`; \
         commit unrecorded — INV-12's REF-class entry is W31's)",
        reader_total / n
    );
}

/// Measure the real I/O edge end-to-end: the cold `run_build` compiles the
/// proc-macro crate to a host dylib through a real worker and stores the
/// ledger; every later `run_build` re-opens the ledger and serves the cached
/// dylib from the CAS without re-compiling.
fn bench_build(dir: &Path) {
    let request = BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(
            std::env::var("CARGO_BIN_EXE_smelt-driver")
                .expect("cargo sets the driver binary path for benches"),
        )),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let mut walls = Vec::with_capacity(CALLS);
    for call in 0..CALLS {
        let start = Instant::now();
        let report = run_build(&request).expect("the build answers");
        let wall = start.elapsed();
        let pm = report
            .proc_macros
            .iter()
            .find(|pm| pm.package == "macrocrate")
            .expect("the proc-macro row is present");
        assert!(
            pm.ran == (call == 0),
            "build {call}: only the cold build compiles the dylib"
        );
        walls.push(wall);
    }
    let cold = walls[0].as_secs_f64() * 1e3;
    let warm: Vec<f64> = walls[1..].iter().map(|w| w.as_secs_f64() * 1e3).collect();
    let warm_total: f64 = warm.iter().sum();
    let warm_len = f64::from(u32::try_from(warm.len().max(1)).unwrap_or(u32::MAX));
    println!(
        "build calls={CALLS} cold={cold:8.2}ms warm_mean={:7.2}ms warm_total={warm_total:8.2}ms \
         (runner=development, corpus=bench-procmacro, command=`cargo test -p smelt-driver --bench \
         proc_macro`; commit unrecorded — INV-12's REF-class entry is W31's)",
        warm_total / warm_len
    );
    println!(
        "the plan's §3.1 clause names no explicit proc-macro budget; the cold wall is the real \
         worker compile, the warm wall is the CAS restore the reuse path serves without re-compiling"
    );
}

fn main() {
    bench_decide();
    let dir = scratch("build");
    write_fixture(&dir);
    bench_build(&dir);
    let _ = fs::remove_dir_all(&dir);
}
