//! W40 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — cargo feature
//! resolution, quoted from the plan order:
//!
//! > "**W40 · Feature resolution · L · smelt-cas ingest + smelt-driver:**
//! >  cargo features beyond first-order folding (default/optional/feature
//! >  unification across the closure, per-unit feature keys). The named
//! >  W37+ boundary. Acceptance: a fixture closure with optional/default
//! >  features builds cold, no-ops warm, and a feature flip rebuilds
//! >  exactly its reach."
//!
//! The first-order fold this order replaces (`Workspace::features_of`)
//! read only the requests workspace manifests make toward a package, and
//! only their literal feature strings: `[features]` values were dropped,
//! `optional = true` was unread, and the `dep:` / `weak-dep` spellings had
//! no model. These tests pin the resolved semantics: a package's enabled
//! set is the fixpoint of (a) every requester's request, (b) the `default`
//! feature's own expansion, (c) each enabled feature's `[features]` list
//! (plain names, `dep:x`, `x/y`, `x?/y`), and (d) the implicit feature an
//! optional dependency creates — with `dep:` suppressing it. An optional
//! dependency that is not enabled gates no edge, and a target whose
//! `required-features` are not enabled is not a unit at all.

use std::collections::BTreeSet;

use smelt_cas::{Error, Graph, Lockfile, Manifest, Profile, TargetKind};

/// The closure the tests resolve: five packages. `app` and `b` are the
/// requesters (the workspace members), `core` carries the `[features]`
/// model (a `dep:` activation and a weak `x?/y` request), `opt` is the
/// optional dependency `app` activates, `weakling` is the optional
/// dependency `core` activates, and `loaf` is core's plain normal dep.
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
 \"loaf\",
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

[[package]]
name = \"loaf\"
version = \"0.1.0\"
";

const APP_MANIFEST: &str = "\
[package]
name = \"app\"
version = \"0.1.0\"
edition = \"2021\"

[features]
default = [\"full\"]
full = [\"dep:opt\", \"core/serde\"]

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
loaf = { version = \"0.1\" }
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

const OPT_MANIFEST: &str = "\
[package]
name = \"opt\"
version = \"0.1.0\"
";

const LOAF_MANIFEST: &str = "\
[package]
name = \"loaf\"
version = \"0.1.0\"
";

fn manifests(app: &str) -> Vec<Manifest> {
    [
        app,
        CORE_MANIFEST,
        B_MANIFEST,
        WEAKLING_MANIFEST,
        OPT_MANIFEST,
        LOAF_MANIFEST,
    ]
    .into_iter()
    .map(|text| Manifest::parse(text.as_bytes()).expect("the fixture manifest parses"))
    .collect()
}

fn ingest(app: &str, lock: &str) -> Graph {
    let lock = Lockfile::parse(lock.as_bytes()).expect("the fixture lock parses");
    let manifests = manifests(app);
    Graph::ingest(&lock, &manifests).expect("the fixture graph resolves")
}

fn dev_lib<'g>(graph: &'g Graph, package: &str) -> &'g smelt_cas::Unit {
    graph
        .units()
        .iter()
        .find(|unit| {
            unit.package == package && unit.profile == Profile::Dev && unit.kind == TargetKind::Lib
        })
        .unwrap_or_else(|| panic!("the graph carries a dev lib unit for {package}"))
}

/// `package`'s dev lib gates a dep lib unit of `dep`.
fn gates(graph: &Graph, package: &str, dep: &str) -> bool {
    let unit = dev_lib(graph, package);
    unit.deps
        .iter()
        .any(|&index| graph.units()[index].package == dep)
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// The resolution fixpoint over the whole closure: `app`'s `dep:opt`
/// activates the optional dependency (its edge gates; the implicit feature
/// is suppressed), `full`'s `core/serde` request lands on `core`, `core`'s
/// `serde = ["dep:weakling"]` activates its own optional dependency, and
/// `b`'s `extras` request turns `core`'s `weakling?/aux` weak request on
/// in the world where `weakling` is enabled — the unification across the
/// closure, not one manifest's first-order wishes.
#[test]
fn the_closure_resolves_optional_default_and_cross_package_features() {
    let graph = ingest(APP_MANIFEST, LOCK);

    // app: root defaults on → {default, full}; `dep:opt` activates the
    // optional dep without the implicit feature.
    let app = dev_lib(&graph, "app");
    assert_eq!(
        app.features,
        set(&["default", "full"]),
        "app's resolved set"
    );
    assert!(gates(&graph, "app", "core"), "the normal dep gates");
    assert!(
        gates(&graph, "app", "opt"),
        "the optional dep activated through dep: gates its edge"
    );

    // core: requested with serde (app) and extras (b), defaults on →
    // {default, serde, extras}; its own `serde` feature activates
    // `weakling`.
    let core = dev_lib(&graph, "core");
    assert_eq!(
        core.features,
        set(&["default", "serde", "extras"]),
        "the union of every requester's request, defaults on"
    );
    assert!(gates(&graph, "core", "loaf"), "core's normal dep gates");
    assert!(
        gates(&graph, "core", "weakling"),
        "the optional dep activated through core's own [features] gates"
    );

    // The activated packages ride the defaults their requesters left on.
    assert_eq!(dev_lib(&graph, "opt").features, set(&["default"]));
    assert_eq!(dev_lib(&graph, "loaf").features, set(&["default"]));

    // b: root defaults on → {default} — b declares no [features] of its
    // own, so only its dependency declaration's request rides outward.
    assert_eq!(dev_lib(&graph, "b").features, set(&["default"]));

    // The weak `weakling?/aux` request is ON in this world: b's `extras`
    // request is enabled on core, `weakling` is enabled (serde), so the
    // weak request fires and `aux` lands on weakling — the unification
    // across the closure, not one manifest's first-order wishes.
    assert_eq!(
        dev_lib(&graph, "weakling").features,
        set(&["default", "aux"]),
        "the weak x?/y request lands once x is enabled by another requester"
    );
}

/// The same closure WITHOUT `b`: nobody requests `core/extras`, so the
/// weak `weakling?/aux` request never fires — `aux` is not in weakling's
/// set. The weak spelling requests only when the dependency is enabled,
/// never activates it.
#[test]
fn weak_dep_syntax_requests_only_when_the_dependency_is_enabled() {
    let lock_without_b: String = LOCK.replace(
        "dependencies = [\n \"core\",\n]\n\n[[package]]\nname = \"opt\"",
        "[[package]]\nname = \"opt\"",
    );
    let manifests = [
        APP_MANIFEST,
        CORE_MANIFEST,
        WEAKLING_MANIFEST,
        OPT_MANIFEST,
        LOAF_MANIFEST,
    ]
    .into_iter()
    .map(|text| Manifest::parse(text.as_bytes()).expect("the fixture manifest parses"))
    .collect::<Vec<_>>();
    let lock = Lockfile::parse(lock_without_b.as_bytes()).expect("the lock parses");
    let graph = Graph::ingest(&lock, &manifests).expect("the graph resolves");

    let core = dev_lib(&graph, "core");
    assert_eq!(core.features, set(&["default", "serde"]));
    assert!(
        gates(&graph, "core", "weakling"),
        "serde still activates weakling"
    );
    assert_eq!(
        dev_lib(&graph, "weakling").features,
        set(&["default"]),
        "no requester enabled extras, so the weak request never fired"
    );
}

/// `dep:x` enables the optional dependency without creating the implicit
/// feature; naming an optional dependency as a feature enables it WITH the
/// implicit feature. Both spellings activate the dependency; only the
/// implicit-feature spelling adds a feature name to the set.
#[test]
fn dep_syntax_suppresses_the_implicit_feature_and_naming_it_creates_it() {
    // The dep: world (the fixture's own app): no "opt" feature name.
    let with_dep = ingest(APP_MANIFEST, LOCK);
    assert!(
        !dev_lib(&with_dep, "app").features.contains("opt"),
        "dep:opt activates the dependency, not an implicit feature"
    );
    assert!(gates(&with_dep, "app", "opt"));

    // The implicit-feature world: `full = ["opt", "core/serde"]` names the
    // optional dependency as a feature — the implicit feature joins the
    // set and the dependency activates.
    let by_name: String = APP_MANIFEST.replace(
        "full = [\"dep:opt\", \"core/serde\"]",
        "full = [\"opt\", \"core/serde\"]",
    );
    let by_name = ingest(&by_name, LOCK);
    let app = dev_lib(&by_name, "app");
    assert_eq!(
        app.features,
        set(&["default", "full", "opt"]),
        "the implicit feature an optional dependency creates joins the set"
    );
    assert!(gates(&by_name, "app", "opt"), "the dependency activates");
}

/// A feature flip rebuilds exactly its reach at the identity level: the
/// flipped package's unit key moves, every dependent's key moves with it
/// (the post-order dependency-key fold), and every package outside the
/// reach keeps its key. Dropping the `core/serde` request from `full`
/// also drops `core`'s activation of `weakling` — the closure's edges
/// follow the features.
#[test]
fn a_feature_flip_moves_exactly_the_reach_of_the_closure() {
    let before = ingest(APP_MANIFEST, LOCK);
    let flipped: String = APP_MANIFEST.replace(
        "full = [\"dep:opt\", \"core/serde\"]",
        "full = [\"dep:opt\"]",
    );
    let after = ingest(&flipped, LOCK);

    let key = |graph: &Graph, package: &str| dev_lib(graph, package).key;
    assert_ne!(
        key(&before, "core"),
        key(&after, "core"),
        "the flipped package moves"
    );
    assert_ne!(
        key(&before, "app"),
        key(&after, "app"),
        "the dependent moves with its dependency's folded features"
    );
    assert_ne!(
        dev_lib(&before, "core").features,
        dev_lib(&after, "core").features,
        "the dropped request leaves core's set"
    );
    assert_eq!(
        dev_lib(&after, "core").features,
        set(&["default", "extras"]),
        "b's extras request survives the flip; serde is gone"
    );
    // weakling IS inside the reach: its `aux` existed only because serde
    // activated it and the weak `weakling?/aux` request fired — the flip
    // drops both. opt/loaf/b sit outside the reach.
    assert_ne!(
        key(&before, "weakling"),
        key(&after, "weakling"),
        "the activation chain's weak request leaves weakling's set"
    );
    assert_eq!(dev_lib(&after, "weakling").features, set(&["default"]));
    assert_eq!(key(&before, "opt"), key(&after, "opt"));
    assert_eq!(key(&before, "loaf"), key(&after, "loaf"));
    assert_ne!(
        key(&before, "b"),
        key(&after, "b"),
        "b is a dependent of the flipped package — the dep-key fold moves it too"
    );
    assert!(
        !gates(&after, "core", "weakling"),
        "the deactivated optional dependency gates no edge"
    );
    assert!(
        gates(&after, "app", "opt"),
        "the dep: activation survives the flip"
    );
}

/// An optional dependency the feature set never enables gates no edge:
/// with `full = []` the activation is gone, `app`'s edge to `opt` is gone
/// (its dependency-key fold moves — the reach), and `opt`'s own identity
/// does not move.
#[test]
fn a_disabled_optional_dependency_gates_no_edge() {
    let disabled: String =
        APP_MANIFEST.replace("full = [\"dep:opt\", \"core/serde\"]", "full = []");
    let before = ingest(APP_MANIFEST, LOCK);
    let after = ingest(&disabled, LOCK);

    let key = |graph: &Graph, package: &str| dev_lib(graph, package).key;
    assert!(gates(&before, "app", "opt"));
    assert!(
        !gates(&after, "app", "opt"),
        "an optional dependency the features never enable is not a dependency"
    );
    assert_ne!(key(&before, "app"), key(&after, "app"));
    assert_eq!(key(&before, "opt"), key(&after, "opt"));
    assert_ne!(
        key(&before, "core"),
        key(&after, "core"),
        "the serde request rode full"
    );
}

/// `required-features` on a target: a bin whose required features are not
/// in the package's resolved set is not a unit at all (cargo skips the
/// target), and a bin whose requirements are met is. The flip that drops
/// `full` drops the bin with it.
#[test]
fn required_features_skip_targets_when_disabled() {
    const WITH_BINS: &str = "\
[package]
name = \"app\"
version = \"0.1.0\"
edition = \"2021\"

[features]
default = [\"full\"]
full = [\"dep:opt\", \"core/serde\"]

[dependencies]
core = { version = \"0.1\" }
opt = { version = \"0.1\", optional = true }

[[bin]]
name = \"needs-full\"
required-features = [\"full\"]

[[bin]]
name = \"needs-ghost\"
required-features = [\"never\"]
";
    let graph = ingest(WITH_BINS, LOCK);
    let bins: Vec<&str> = graph
        .units()
        .iter()
        .filter(|unit| unit.package == "app" && unit.kind == TargetKind::Bin)
        .map(|unit| unit.name.as_str())
        .collect();
    assert!(
        bins.contains(&"needs-full"),
        "the bin whose required features are enabled is a unit"
    );
    assert!(
        !bins.contains(&"needs-ghost"),
        "the bin whose required features are disabled is not a unit"
    );

    // The unenabling flip: `full` leaves the default set (its own list is
    // irrelevant — the flip is `default`'s), so the requirement is unmet.
    let full_off: String = WITH_BINS.replace("default = [\"full\"]", "default = []");
    let graph = ingest(&full_off, LOCK);
    let bins: Vec<&str> = graph
        .units()
        .iter()
        .filter(|unit| unit.package == "app" && unit.kind == TargetKind::Bin)
        .map(|unit| unit.name.as_str())
        .collect();
    assert!(
        !bins.contains(&"needs-full"),
        "the flip that drops `full` drops the bin that required it"
    );
}

/// Unknown feature references refuse: `dep:` naming a dependency that is
/// not optional, and a feature name that is neither declared nor an
/// optional dependency. Cargo errors on both; the resolver refuses the
/// same missing-input way, never guessing a set.
#[test]
fn unknown_feature_references_refuse() {
    let non_optional: String = APP_MANIFEST.replace(
        "full = [\"dep:opt\", \"core/serde\"]",
        "full = [\"dep:core\"]",
    );
    let lock = Lockfile::parse(LOCK.as_bytes()).expect("the lock parses");
    let refs = manifests(&non_optional);
    let error = Graph::ingest(&lock, &refs)
        .expect_err("dep: on a non-optional dependency is a cargo error");
    assert!(
        matches!(error, Error::Ingest(_)),
        "the refusal names the misspelling"
    );

    let ghost: String =
        APP_MANIFEST.replace("full = [\"dep:opt\", \"core/serde\"]", "full = [\"ghost\"]");
    let ghost_refs = manifests(&ghost);
    let error =
        Graph::ingest(&lock, &ghost_refs).expect_err("an unknown feature name is a cargo error");
    assert!(matches!(error, Error::Ingest(_)));
}
