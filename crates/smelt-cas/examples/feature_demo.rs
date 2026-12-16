//! W40 feature-resolution demo: the closure's enabled feature sets, resolved
//! by the fixpoint the order landed in `smelt_cas::ingest` — not by cargo.
//!
//! The fixture is the plan line's own shape: a workspace member whose
//! `[features]` carries a default feature, a `dep:` activation of an
//! optional dependency, and a cross-package `x/y` request; the dependency
//! side carries its own optional dependency activated by its requested
//! feature. The demo prints each unit's resolved feature set — the fold
//! that lands in the unit key, the rustc argv (`--cfg feature="…"`, the
//! driver's half), and the record's `Flags` read — plus the edges the
//! resolution gates, then hands the adjacency to the §2.3.6 scheduler.

use std::collections::{BTreeMap, BTreeSet};

use smelt_cas::{Graph, Lockfile, Manifest, Profile, TargetKind, drive_sched};

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// The closure: `app` activates its optional dep `opt` by naming it (the
/// implicit-feature spelling) and requests `core`'s `serde`; `core`'s
/// `serde = ["dep:weakling"]` activates its own optional dependency; `b`
/// requests `core`'s `extras`, whose weak `weakling?/aux` request fires
/// only because `serde` enabled `weakling` — the unification across the
/// closure in one fixture.
const LOCK: &str = "\
version = 4

[[package]]
name = \"app\"
version = \"0.1.0\"
source = \"local\"
dependencies = [
 \"core\",
 \"opt\",
]

[[package]]
name = \"core\"
version = \"0.1.0\"
source = \"local\"
dependencies = [
 \"weakling\",
]

[[package]]
name = \"b\"
version = \"0.1.0\"
source = \"local\"
dependencies = [
 \"core\",
]

[[package]]
name = \"opt\"
version = \"0.1.0\"

[[package]]
name = \"weakling\"
version = \"0.1.0\"
";

const APP_MANIFEST: &str = "\
[package]
name = \"app\"
version = \"0.1.0\"
edition = \"2021\"

[features]
default = [\"full\"]
full = [\"opt\", \"core/serde\"]

[dependencies]
core = { version = \"0.1\" }
opt = { version = \"0.1\", optional = true }
";

const CORE_MANIFEST: &str = "\
[package]
name = \"core\"
version = \"0.1.0\"
edition = \"2021\"

[features]
serde = [\"dep:weakling\"]
extras = [\"weakling?/aux\"]

[dependencies]
weakling = { version = \"0.1\", optional = true }
";

const B_MANIFEST: &str = "\
[package]
name = \"b\"
version = \"0.1.0\"

[dependencies]
core = { version = \"0.1\", features = [\"extras\"] }
";

const WEAKLING_MANIFEST: &str = "\
[package]
name = \"weakling\"
version = \"0.1.0\"

[features]
aux = []
";

fn main() {
    let lock = Lockfile::parse(LOCK.as_bytes()).expect("the demo lock parses");
    let manifests = [APP_MANIFEST, CORE_MANIFEST, B_MANIFEST, WEAKLING_MANIFEST]
        .into_iter()
        .map(|text| Manifest::parse(text.as_bytes()).expect("the demo manifest parses"))
        .collect::<Vec<_>>();
    let graph = Graph::ingest(&lock, &manifests).expect("the demo closure resolves");

    println!(
        "resolved {} dev lib units across {} packages — the enabled sets, the closure's fixpoint:",
        graph
            .units()
            .iter()
            .filter(|unit| unit.profile == Profile::Dev && unit.kind == TargetKind::Lib)
            .count(),
        lock.packages.len()
    );
    let expected: BTreeMap<&str, BTreeSet<String>> = BTreeMap::from([
        ("app", set(&["default", "full", "opt"])),
        ("core", set(&["default", "serde", "extras"])),
        ("b", set(&["default"])),
        ("opt", set(&["default"])),
        ("weakling", set(&["default", "aux"])),
    ]);
    for (package, want) in &expected {
        let unit = graph
            .units()
            .iter()
            .find(|unit| {
                unit.package == *package
                    && unit.profile == Profile::Dev
                    && unit.kind == TargetKind::Lib
            })
            .expect("the demo closure carries every package");
        let deps: Vec<String> = unit
            .deps
            .iter()
            .map(|&dep| graph.units()[dep].package.clone())
            .collect();
        println!(
            "  {package:<9} features {:?} (want {:?}) -> gates {deps:?}",
            unit.features, want
        );
        assert_eq!(&unit.features, want, "{package}'s resolved set");
    }

    println!();
    println!("the argv the driver spells for app's dev lib (W40's fold, rustc's two-token form):");
    for feature in &graph.units()[0].features {
        println!("  --cfg feature=\"{feature}\"");
    }

    let adjacency = graph.sched_adjacency();
    let slices: Vec<&[usize]> = adjacency.iter().map(Vec::as_slice).collect();
    let report = drive_sched(&slices, &[], false, false);
    println!();
    println!(
        "the §2.3.6 scheduler rides the resolved adjacency: {} runs, {} violations",
        report.runs.len(),
        report.violations.len()
    );
    assert!(
        report.violations.is_empty(),
        "the resolved closure schedules cleanly"
    );
}
