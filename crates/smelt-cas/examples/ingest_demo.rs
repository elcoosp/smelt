//! Cargo graph ingestion demo: the unit DAG parsed by content, never by cargo.
//!
//! Mirrors §1.4 `smelt build` step 2 and §2.1: a `Cargo.lock` and a workspace
//! manifest — the bytes, no process spawned — ingest into the unit DAG
//! (`package × profile × target`) with features folded into the unit
//! identity. The demo prints the folded feature sets and the unit keys, then
//! hands the graph's adjacency to the §2.3.6 two-phase scheduler and prints
//! the FE/CG makespan — the seam the ingestion feeds.

use std::fmt::Write as _;

use smelt_cas::{Graph, Key, Lockfile, Manifest, TargetKind, drive_sched};

/// The first eight key bytes as hex — enough to eyeball unit identities.
fn hex_prefix(key: &Key) -> String {
    let mut hex = String::new();
    for byte in &key.as_bytes()[..8] {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

const LOCK: &str = "\
version = 4

[[package]]
name = \"smelt-demo\"
version = \"0.1.0\"
source = \"local\"
dependencies = [
 \"tinyvec\",
 \"gpu-affine\",
]

[[package]]
name = \"tinyvec\"
version = \"1.6.0\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"

[[package]]
name = \"gpu-affine\"
version = \"0.4.1\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"
dependencies = [
 \"tinyvec\",
]
";

const MANIFEST: &str = "\
[package]
name = \"smelt-demo\"
version = \"0.1.0\"
edition = \"2024\"

[[bin]]
name = \"demo\"

[[test]]
name = \"core\"

[dependencies]
tinyvec = { version = \"1.6\", features = [\"alloc\"] }
gpu-affine = { version = \"0.4\", default-features = false, features = [\"wgpu\"] }

[dev-dependencies]
gpu-affine = { version = \"0.4\", features = [\"cuda\"] }
";

fn main() {
    let lock = Lockfile::parse(LOCK.as_bytes()).expect("the demo lock parses");
    let manifest = Manifest::parse(MANIFEST.as_bytes()).expect("the demo manifest parses");
    let graph = Graph::ingest(&lock, &[manifest]).expect("the demo workspace resolves");

    println!(
        "ingested {} units from 3 resolved packages, by content, without running cargo:",
        graph.len()
    );
    for unit in graph.units() {
        println!(
            "  {:>14} {:>7} {:>4} {:<10} features {:?} -> key {}",
            unit.package,
            unit.profile.label(),
            unit.kind.label(),
            unit.name,
            unit.features,
            hex_prefix(&unit.key)
        );
    }
    println!(
        "tinyvec's dev lib folds {{alloc, default}} — gpu-affine's folds the union of the \
         normal request ({{wgpu}}) and the dev request ({{cuda}}), so its test and bench \
         units see {{cuda, default, wgpu}}; the dependency's key feeds every dependent's key."
    );

    let adjacency = graph.sched_adjacency();
    let slices: Vec<&[usize]> = adjacency.iter().map(Vec::as_slice).collect();
    let report = drive_sched(&slices, &[], false, false);
    let bins: Vec<&str> = graph
        .units()
        .iter()
        .filter(|unit| unit.kind == TargetKind::Bin)
        .map(|unit| unit.name.as_str())
        .collect();
    println!(
        "§2.3.6 schedule over the ingested graph: makespan {} steps, violations {:?}; \
         bin units {bins:?} gate on their dependency lib units' FE, never their CG.",
        report.makespan, report.violations
    );
}
