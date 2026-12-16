//! Cargo graph ingestion bench: parse a 50-package lockfile + manifests into
//! the unit DAG.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the parse and
//! ingest timings and asserts the ingested graph's shape (every resolved
//! package carries a lib unit per profile), so `cargo test --benches` is
//! green.

use std::fmt::Write as _;
use std::time::Instant;

use smelt_cas::{Graph, Lockfile, Manifest, Profile, TargetKind};

/// Packages in the synthetic workspace: one member plus 49 registry deps.
const PACKAGES: u32 = 50;
/// Ingest iterations per timing sample.
const ITERATIONS: u32 = 200;

/// The synthetic lock: `member` depends on every `dep-N`; each dep-N depends
/// on its successor, forming the cascade shape §4.1 prices.
fn fixture_lock() -> String {
    let mut lock = String::from("version = 4\n\n");
    lock.push_str("[[package]]\nname = \"member\"\nversion = \"0.1.0\"\nsource = \"local\"\ndependencies = [\n");
    for i in 1..PACKAGES {
        let _ = writeln!(lock, " \"dep-{i}\",");
    }
    lock.push_str("]\n\n");
    for i in 1..PACKAGES {
        let _ = write!(
            lock,
            "[[package]]\nname = \"dep-{i}\"\nversion = \"1.{i}.0\"\n"
        );
        if i + 1 < PACKAGES {
            let _ = write!(lock, "dependencies = [\n \"dep-{}\"\n]\n", i + 1);
        }
        lock.push('\n');
    }
    lock
}

/// The member manifest: a lib, a bin, and a feature request per dependency.
fn fixture_manifest() -> String {
    let mut manifest = String::from(
        "[package]\nname = \"member\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"demo\"\n\n[dependencies]\n",
    );
    for i in 1..PACKAGES {
        let _ = writeln!(
            manifest,
            "dep-{i} = {{ version = \"1.{i}\", features = [\"serde\"] }}"
        );
    }
    manifest
}

fn main() {
    let lock_bytes = fixture_lock();
    let manifest_bytes = fixture_manifest();

    let start = Instant::now();
    let lock = Lockfile::parse(lock_bytes.as_bytes()).expect("the fixture lock parses");
    let parse_us = start.elapsed().as_micros();

    let start = Instant::now();
    let manifest = Manifest::parse(manifest_bytes.as_bytes()).expect("the fixture manifest parses");
    let manifest_us = start.elapsed().as_micros();

    let start = Instant::now();
    let manifests = [manifest];
    let mut graph = None;
    for _ in 0..ITERATIONS {
        graph = Some(Graph::ingest(&lock, &manifests).expect("the fixture resolves"));
    }
    let ingest_us = start.elapsed().as_micros() / u128::from(ITERATIONS);

    let graph = graph.expect("at least one ingest ran");
    let lib_units = graph
        .units()
        .iter()
        .filter(|unit| unit.kind == TargetKind::Lib)
        .count();
    let release_libs = graph
        .units()
        .iter()
        .filter(|unit| unit.kind == TargetKind::Lib && unit.profile == Profile::Release)
        .count();

    println!("lockfile parse:        {parse_us:>8} µs ({PACKAGES} packages)");
    println!("manifest parse:        {manifest_us:>8} µs");
    println!("ingest (avg):          {ingest_us:>8} µs over {ITERATIONS} runs");
    println!(
        "units: {} total, {} lib units ({release_libs} in release)",
        graph.len(),
        lib_units
    );

    // The unit DAG is package × profile × target: every resolved package
    // carries a lib unit per profile, and the member adds its bin units.
    assert_eq!(
        release_libs,
        usize::try_from(PACKAGES).unwrap_or(0),
        "every resolved package has a release lib unit"
    );
    assert!(graph.len() > 2 * usize::try_from(PACKAGES).unwrap_or(0));
}
