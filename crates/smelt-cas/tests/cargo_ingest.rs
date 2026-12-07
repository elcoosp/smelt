//! Cargo graph ingestion acceptance tests.
//!
//! These pin the plan's §1.4 `smelt build` step 2 and §2.1 "Cargo
//! metadata/graph ingestion without running Cargo builds", quoted verbatim
//! from `docs/ARCHITECTURE.md`:
//!
//! §1.4, `smelt build`, step 2:
//! > "ingest crate graph: parse Cargo.lock + workspace manifests by CONTENT
//! >  (never run cargo). Build unit DAG (package × profile × target)."
//!
//! §2.1:
//! > "**Cargo metadata/graph ingestion without running Cargo builds.** We
//! >  parse `Cargo.lock` (the resolved graph) and the workspace `Cargo.toml`s
//! >  by content. The unit graph is `package × profile × target`; features
//! >  fold into the unit identity. We never invoke `cargo build` — Cargo
//! >  remains the user's command."
//!
//! The first test pins the acceptance criterion: ingesting a lockfile and the
//! workspace manifests yields the unit DAG — every package × profile ×
//! target combination the workspace builds, including the resolved external
//! packages' lib units. The other tests pin the §2.1 "by CONTENT" clause
//! (reformatting the inputs cannot change a unit's identity), the feature
//! folding into the unit identity, the never-guess error when a manifest
//! names a package the lockfile does not resolve, and the hand-off to the
//! §2.3.6 two-phase scheduler, whose adjacency the ingestion now supplies.

use smelt_cas::{
    Graph, Lockfile, Manifest, MemoryStore, Profile, Store, Tag, TargetKind, drive_sched,
};

/// The resolved graph: a workspace package and one registry dependency.
const LOCK: &str = "\
version = 4

[[package]]
name = \"smelt-demo\"
version = \"0.1.0\"
source = \"local\"
dependencies = [
 \"tinyvec\",
]

[[package]]
name = \"tinyvec\"
version = \"1.6.0\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"
";

/// The workspace manifest: one lib, one bin, one test, and a feature request
/// for the dependency.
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
";

fn ingest(lock: &str, manifest: &str) -> Graph {
    let lock = Lockfile::parse(lock.as_bytes()).expect("the fixture lock parses");
    let manifest = Manifest::parse(manifest.as_bytes()).expect("the fixture manifest parses");
    Graph::ingest(&lock, &[manifest]).expect("the fixture graph resolves")
}

/// §1.4 build step 2: the unit DAG is `package × profile × target` — the
/// workspace package's lib, bin, and test units in both profiles, plus every
/// resolved external package's lib unit in both profiles.
#[test]
fn unit_dag_spans_package_profile_target() {
    let graph = ingest(LOCK, MANIFEST);
    // smelt-demo: lib (implicit) + bin + test; tinyvec: lib. Two profiles each.
    assert_eq!(graph.len(), 4 * 2, "package × profile × target");
    for profile in [Profile::Dev, Profile::Release] {
        let names: Vec<(&str, TargetKind, String)> = graph
            .units()
            .iter()
            .filter(|unit| unit.profile == profile)
            .map(|unit| (unit.package.as_str(), unit.kind, unit.name.clone()))
            .collect();
        assert!(names.contains(&("smelt-demo", TargetKind::Lib, "smelt-demo".into())));
        assert!(names.contains(&("smelt-demo", TargetKind::Bin, "demo".into())));
        assert!(names.contains(&("smelt-demo", TargetKind::Test, "core".into())));
        assert!(names.contains(&("tinyvec", TargetKind::Lib, "tinyvec".into())));
    }
}

/// The dev-profile lib unit of `package` in the graph.
fn unit_of<'g>(graph: &'g Graph, package: &str, profile: Profile) -> &'g smelt_cas::Unit {
    graph
        .units()
        .iter()
        .find(|unit| unit.package == package && unit.profile == profile)
        .expect("the fixture builds the package in every profile")
}

/// §2.1 "features fold into the unit identity": the dependency's unit carries
/// the features the workspace manifest requests, and two workspaces that
/// request different feature sets of the same package produce different unit
/// keys — for the dependency and for every unit that reaches it.
#[test]
fn features_fold_into_unit_identity() {
    let without = ingest(LOCK, MANIFEST);
    let with_extra = ingest(
        LOCK,
        &MANIFEST.replace(
            "features = [\"alloc\"]",
            "features = [\"alloc\", \"serde\"]",
        ),
    );

    let tiny = unit_of(&without, "tinyvec", Profile::Dev);
    assert!(
        tiny.features.contains("alloc"),
        "the requested feature folds into the dependency's unit"
    );
    assert!(
        tiny.features.contains("default"),
        "default features fold in unless every requester disabled them"
    );

    let tiny_extra = unit_of(&with_extra, "tinyvec", Profile::Dev);
    assert_ne!(
        tiny.key, tiny_extra.key,
        "features fold into the unit identity"
    );

    let demo = unit_of(&without, "smelt-demo", Profile::Dev);
    let demo_extra = unit_of(&with_extra, "smelt-demo", Profile::Dev);
    assert_ne!(
        demo.key, demo_extra.key,
        "a dependent's identity reaches its dependency's folded features"
    );
}

/// §2.1 "parse … by CONTENT": identity comes from the parsed semantics, never
/// from the bytes' formatting — the §3.6 edit-invariance reading for inputs.
/// A lockfile and manifest that differ only in whitespace and comments ingest
/// to the same unit keys, and the same bytes always ingest to the same graph.
#[test]
fn parse_by_content_not_by_formatting() {
    let graph = ingest(LOCK, MANIFEST);
    let again = ingest(LOCK, MANIFEST);
    let keys_of = |g: &Graph| g.units().iter().map(|unit| unit.key).collect::<Vec<_>>();
    assert_eq!(keys_of(&graph), keys_of(&again), "same bytes, same graph");

    let reformatted_lock = LOCK.replace(
        "dependencies = [\n \"tinyvec\",\n]",
        "dependencies = [ \"tinyvec\" ]",
    );
    let reformatted_manifest = format!("{MANIFEST}\n# a trailing comment\n");
    let other = ingest(&reformatted_lock, &reformatted_manifest);
    assert_eq!(
        keys_of(&graph),
        keys_of(&other),
        "formatting and comments are not identity"
    );
}

/// The lockfile is the resolved graph (§2.1: "We parse `Cargo.lock` (the
/// resolved graph)"): a manifest dependency the lock does not resolve is an
/// error, never a guessed node.
#[test]
fn dependency_missing_from_lock_errors() {
    let ghost = MANIFEST.replace(
        "tinyvec = { version = \"1.6\", features = [\"alloc\"] }",
        "ghost = \"1.0\"",
    );
    let lock = Lockfile::parse(LOCK.as_bytes()).expect("the fixture lock parses");
    let manifest = Manifest::parse(ghost.as_bytes()).expect("the fixture manifest parses");
    let err =
        Graph::ingest(&lock, &[manifest]).expect_err("an unresolved dependency cannot be guessed");
    assert!(matches!(err, smelt_cas::Error::Ingest(_)));
}

/// The ingestion hands the §2.3.6 scheduler its adjacency: scheduling the
/// ingested graph's FE/CG nodes has zero violations, and every unit's entry
/// names exactly its dependency lib units.
#[test]
fn sched_consumes_the_ingested_adjacency() {
    let graph = ingest(LOCK, MANIFEST);
    let adjacency = graph.sched_adjacency();
    assert_eq!(adjacency.len(), graph.len());
    let demo = graph
        .units()
        .iter()
        .find(|unit| unit.package == "smelt-demo" && unit.kind == TargetKind::Lib)
        .expect("the implicit lib unit exists");
    let tiny_idx = graph
        .units()
        .iter()
        .position(|unit| unit.package == "tinyvec" && unit.kind == TargetKind::Lib)
        .expect("the dependency lib unit exists");
    assert!(
        adjacency[demo_index(&graph, demo.key)].contains(&tiny_idx),
        "the workspace lib unit gates on its dependency's lib unit"
    );

    let slices: Vec<&[usize]> = adjacency.iter().map(Vec::as_slice).collect();
    let report = drive_sched(&slices, &[], false, false);
    assert!(
        report.violations.is_empty(),
        "the ingested graph must schedule cleanly under §2.3.6"
    );
}

fn demo_index(graph: &Graph, key: smelt_cas::Key) -> usize {
    graph
        .units()
        .iter()
        .position(|unit| unit.key == key)
        .expect("the unit key is in the graph")
}

/// The ingested graph round-trips through the CAS: the whole unit DAG encodes
/// deterministically and the encoded record is stored as a content-addressed
/// blob — the workspace shape a generation certificate can record — and
/// reopens from the store with the same units, keys, and adjacency.
#[test]
fn graph_encodes_and_stores_deterministically() {
    let graph = ingest(LOCK, MANIFEST);
    let bytes = graph.encode().expect("a real graph fits its fields");

    let mut store = MemoryStore::new();
    let key = smelt_cas::Key::of(&bytes);
    store
        .insert(key, Tag::Blob.pack(false), &bytes)
        .expect("a content key stores its own bytes");
    store.commit().expect("the workspace record commits");

    let (tag, stored) = store
        .get(&key)
        .expect("the committed generation verifies")
        .expect("the workspace record is committed");
    assert_eq!(tag, Tag::Blob.pack(false));
    let reopened = Graph::decode(&stored).expect("the encoded graph reopens");
    let keys_of = |g: &Graph| g.units().iter().map(|unit| unit.key).collect::<Vec<_>>();
    assert_eq!(keys_of(&graph), keys_of(&reopened));
    assert_eq!(graph.sched_adjacency(), reopened.sched_adjacency());
    assert_eq!(graph.workspace_units(), reopened.workspace_units());
}
