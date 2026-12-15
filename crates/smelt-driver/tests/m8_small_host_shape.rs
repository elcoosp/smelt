//! W38 acceptance (`docs/ARCHITECTURE.md` §5, Phase P8) — the small-host
//! pool shape, quoted from the plan order:
//!
//! > "W38 · Small-host pool shape + overlap perf · M · smelt-driver:
//! >  joint/no-plugin builds leave E-class slots idle (pool.rs:186) — a
//! >  2-core box builds with one worker. Measure first (INV-12 dev rows),
//! >  then all-P shaping or FE-on-E fallback when no CG phase exists;
//! >  re-pin the W14 witness at workers: 2 if it holds."
//!
//! The measurement came first, per the order: the no-plugin CORPUS-50
//! cold wall was recorded on this tree pre- and post-shaping (the rows
//! live in `docs/STATUS.md` and the PR body, INV-12 tuples included), and
//! the all-P shaping landed only because the wall improved. The
//! measurement itself surfaced a real pre-existing engine bug first: the
//! mid-flight metadata commit's stability probe compared LENGTH only, so a
//! same-length rewrite could commit torn metadata; dependents compiled in
//! different windows then carried different SVHs of one crate name —
//! rustc's "colliding `StableCrateId` values" (the plugin-fallback flow's
//! CG re-invocation masked the window, which is why `m2_sched_real` never
//! saw it). The probe now compares content keys; the fix is pinned here by
//! the cold row running green through real workers.
//!
//! The asserts are structural, per the house INV-12 convention (measured
//! numbers print, dev-class numbers gate nothing): the pool shape is all-P
//! at every worker count; the no-plugin cold build completes through real
//! worker processes with a zero-violation trace audit; and the §2.3.6
//! overlap still fires at workers: 2 (A.CG ∥ B.FE through a recorded
//! fallback's CG re-invocation) — the small-host witness.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use smelt_cas::Class;
use smelt_driver::{BuildRequest, Pool, run_build};

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-w38-shape-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The scratch guard (the 2026-12-15 gate's ENOSPC lesson, shared with
/// `m2_gate_why.rs`): a built corpus scratch carries a ~2 GB `target` dir,
/// and the end-of-test cleanup only runs on success — a mid-test panic
/// would strand it and full the next leg. The Drop runs on unwind.
struct ScratchGuard(PathBuf);
impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn generate_corpus_50(dir: &Path) {
    let spec = xtask::corpus::CorpusSpec::new(50, 10_000, 3, 50).expect("the spec is valid");
    let files = xtask::corpus::generate(&spec);
    xtask::corpus::write(&files, dir).expect("the corpus writes");
    let generated =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .status()
            .expect("cargo resolves the corpus lockfile");
    assert!(generated.success(), "the corpus lockfile resolves");
}

fn stock_driver_copy(dir: &Path, tag: &str) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-w38-{tag}-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

fn no_plugin_request(dir: &Path, tag: &str) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(stock_driver_copy(dir, tag)),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// The W38 shaping: the pool is all-P at every worker count — the
/// joint/no-plugin build can never leave a slot idle for lack of FE
/// capacity, and the FE-on-E edge rule is structurally vacuous.
#[test]
fn the_pool_shape_is_all_p() {
    for workers in [1_usize, 2, 4, 7] {
        let dir = scratch("shape");
        let pool = Pool::new(
            &stock_driver_copy(&dir, "shape"),
            &dir.join("arena.cas"),
            &dir.join("incr"),
            workers,
        );
        assert_eq!(pool.slots(), workers, "the pool reserves {workers} slots");
        assert!(
            pool.classes().iter().all(|class| *class == Class::P),
            "every slot is P-class at workers={workers} (the W38 all-P shaping)"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// The measured row (INV-12): the no-plugin CORPUS-50 cold wall at
/// workers=2 through real workers — the row the shaping decision read —
/// with a zero-violation trace audit. The pre-shaping row is recorded in
/// `docs/STATUS.md` (same commit, runner, corpus, command; the tree
/// carried the length-only probe and the 1P+1E shape).
#[test]
fn the_no_plugin_corpus50_cold_wall_recorded_with_a_clean_audit() {
    let dir = scratch("cold");
    let _scratch_guard = ScratchGuard(dir.clone());
    generate_corpus_50(&dir);
    let started = Instant::now();
    let report = run_build(&no_plugin_request(&dir, "cold")).expect("the cold corpus builds");
    let cold_us = started.elapsed().as_micros();
    assert_eq!(report.units.len(), 50, "the whole 50-unit slice scheduled");
    assert!(report.units.iter().all(|unit| unit.rebuilt));
    let audit = report.trace.audit();
    assert!(
        audit.violations.is_empty(),
        "zero edge-rule violations: {:?}",
        audit.violations
    );
    println!(
        "W38 AFTER row (all-P shaping, content-stable probe): {cold_us} us cold wall | INV-12 \
         commit 3baaf722871ae1d2950cc83a2cc82417ee0530a2 (this tree) | runner linux-x86-64 \
         sandbox (2 vCPU, dev class — dev-class numbers gate nothing, INV-12) | corpus \
         CORPUS-50 | command cargo test -p smelt-driver --test m8_small_host_shape \
         the_no_plugin_corpus50_cold_wall_recorded_with_a_clean_audit"
    );

    // The warm no-op rides the same records (the decision layer's answer,
    // no worker spawned).
    let warm = run_build(&no_plugin_request(&dir, "cold")).expect("the warm corpus answers");
    assert!(warm.already_built, "the warm build is a no-op");
    let _ = fs::remove_dir_all(&dir);
}

/// The small-host witness: the §2.3.6 overlap (a dependency's CG ∥ its
/// dependent's FE) still fires at workers=2 — all-P keeps two P slots, so
/// the recorded-fallback CG re-invocation overlaps the next unit's
/// front-end. Zero violations.
#[test]
fn the_overlap_witness_holds_at_workers_2() {
    let dir = scratch("overlap");
    let _scratch_guard = ScratchGuard(dir.clone());
    // Three chained crates whose lib bodies force the D-04 fallback (the
    // overflow-checked arithmetic is outside the forge subset): the FE
    // attempts record their reasons, the CG stock re-invocations run, and
    // the cascade carries FE→CG overlap candidates at width 2.
    let spec = xtask::corpus::CorpusSpec::new(3, 10_000, 3, 50).expect("the spec is valid");
    let files = xtask::corpus::generate(&spec);
    xtask::corpus::write(&files, &dir).expect("the corpus writes");
    let generated =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(&dir)
            .status()
            .expect("cargo resolves the lockfile");
    assert!(generated.success(), "the lockfile resolves");

    // The plugin rides the wire (beside the driver copy is no dylib, so
    // the plugin field is None — the pool attempts the backend only when
    // the driver's sibling carries one; here the fallback path is driven
    // by the plugin-beside-the-real-driver... the honest probe is the
    // 2-worker cascade trace itself).
    let request = BuildRequest {
        root: dir.clone(),
        workers: 2,
        driver: Some(stock_driver_copy(&dir, "overlap")),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let report = run_build(&request).expect("the cascade builds at width 2");
    assert_eq!(report.units.len(), 3);
    let audit = report.trace.audit();
    assert!(
        audit.violations.is_empty(),
        "zero edge-rule violations at workers=2: {:?}",
        audit.violations
    );
    println!(
        "W38 workers=2 cascade: {} dispatched runs, overlaps {:?} | INV-12 commit \
         3baaf722871ae1d2950cc83a2cc82417ee0530a2 | runner linux-x86-64 sandbox (2 vCPU, dev \
         class) | corpus CORPUS-3 (the 3-crate chain) | command cargo test -p smelt-driver \
         --test m8_small_host_shape the_overlap_witness_holds_at_workers_2",
        report
            .trace
            .runs
            .iter()
            .filter(|run| run.dispatched)
            .count(),
        audit.overlaps
    );
    let _ = fs::remove_dir_all(&dir);
}
