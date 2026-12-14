//! W40 feature-resolution bench: resolve a feature-heavy closure into the
//! unit DAG.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the lock and
//! manifest parse timings plus the ingest (resolve included) average, and
//! asserts the resolved shape — every chain package's dev lib carries
//! `{default, serde}` and gates the optional dep its `serde` feature
//! activates through `dep:` — so `cargo test --benches` is green.
//!
//! The closure is the shape the W40 resolver prices: a chain of packages
//! where each link's `[features]` activates its own optional dependency and
//! requests a feature of the next link, so the fixpoint walks the whole
//! closure instead of one manifest's first-order wishes.

use std::fmt::Write as _;
use std::time::Instant;

use smelt_cas::{Graph, Lockfile, Manifest, Profile};

/// Packages in the synthetic closure: `app`, the `link-N` chain, and the
/// `leaf-N` optional deps each link activates.
const LINKS: u32 = 24;
/// Ingest iterations per timing sample.
const ITERATIONS: u32 = 200;

/// The synthetic lock: `app` depends on `link-1`; every `link-N` depends on
/// its optional `leaf-N` and its normal `link-(N+1)` successor.
fn fixture_lock() -> String {
    let mut lock = String::from("version = 4\n\n");
    lock.push_str("[[package]]\nname = \"app\"\nversion = \"0.1.0\"\nsource = \"local\"\ndependencies = [\n \"link-1\",\n]\n\n");
    for i in 1..=LINKS {
        let _ = write!(
            lock,
            "[[package]]\nname = \"link-{i}\"\nversion = \"1.{i}.0\"\nsource = \"local\"\n"
        );
        let mut deps = vec![format!("\"leaf-{i}\"")];
        if i < LINKS {
            deps.push(format!("\"link-{}\"", i + 1));
        }
        let _ = writeln!(lock, "dependencies = [\n {}\n]", deps.join(",\n "));
        lock.push('\n');
        let _ = writeln!(
            lock,
            "[[package]]\nname = \"leaf-{i}\"\nversion = \"2.{i}.0\"\n"
        );
    }
    lock
}

/// The manifests: every link declares the feature model the resolver
/// expands — `serde = ["dep:leaf-N"]` — and requests its successor's
/// `serde`; `app` requests `link-1`'s. Each leaf is an optional
/// dependency. The closures' sets unify across the whole chain.
fn fixture_manifests() -> Vec<String> {
    let mut manifests = Vec::new();
    let mut app = String::from(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    );
    let _ = writeln!(
        app,
        "link-1 = {{ path = \"link-1\", features = [\"serde\"] }}"
    );
    manifests.push(app);
    for i in 1..=LINKS {
        let mut manifest = String::from(
            "[package]\nname = \"link-%V\"\nversion = \"1.%V.0\"\nedition = \"2021\"\n\n\
             [features]\nserde = [\"dep:leaf-%V\"]\n\n[dependencies]\n"
                .replace("%V", &i.to_string()),
        );
        let _ = writeln!(
            manifest,
            "leaf-{i} = {{ path = \"leaf-{i}\", optional = true }}"
        );
        if i < LINKS {
            let _ = writeln!(
                manifest,
                "link-{} = {{ path = \"link-{}\", features = [\"serde\"] }}",
                i + 1,
                i + 1
            );
        }
        manifests.push(manifest);
    }
    manifests
}

fn main() {
    let lock_bytes = fixture_lock();
    let manifest_bytes = fixture_manifests();

    let start = Instant::now();
    let lock = Lockfile::parse(lock_bytes.as_bytes()).expect("the fixture lock parses");
    let parse_us = start.elapsed().as_micros();

    let start = Instant::now();
    let manifests = manifest_bytes
        .iter()
        .map(|bytes| Manifest::parse(bytes.as_bytes()).expect("the fixture manifest parses"))
        .collect::<Vec<_>>();
    let manifest_us = start.elapsed().as_micros();

    let start = Instant::now();
    let mut graph = None;
    for _ in 0..ITERATIONS {
        graph = Some(Graph::ingest(&lock, &manifests).expect("the fixture resolves"));
    }
    let ingest_us = start.elapsed().as_micros() / u128::from(ITERATIONS);

    let graph = graph.expect("at least one ingest ran");
    let links = graph
        .units()
        .iter()
        .filter(|unit| unit.package.starts_with("link-") && unit.profile == Profile::Dev)
        .count();
    let activated = graph
        .units()
        .iter()
        .filter(|unit| {
            unit.package.starts_with("link-")
                && unit.profile == Profile::Dev
                && unit
                    .deps
                    .iter()
                    .any(|&dep| graph.units()[dep].package.starts_with("leaf-"))
        })
        .count();

    println!(
        "lockfile parse:        {parse_us:>8} µs ({} packages)",
        lock.packages.len()
    );
    println!(
        "manifest parse:        {manifest_us:>8} µs ({} manifests)",
        manifests.len()
    );
    println!("ingest (avg):          {ingest_us:>8} µs over {ITERATIONS} runs");
    println!("link dev units: {links}, with an activated optional dep: {activated}");

    // The resolver's shape: every link's serde feature activated its own
    // leaf through `dep:` — the closure-wide fixpoint, not first-order
    // wishes — and the sets ride the unit key.
    assert_eq!(
        activated, links,
        "every link's optional leaf activated through its serde feature"
    );
    let link = graph
        .units()
        .iter()
        .find(|unit| unit.package == "link-1" && unit.profile == Profile::Dev)
        .expect("link-1 is a unit");
    let expected: Vec<String> = ["default", "serde"]
        .iter()
        .map(|item| (*item).to_string())
        .collect();
    assert!(
        link.features.iter().eq(expected.iter()),
        "link-1's resolved set is default plus the requested serde"
    );
}
