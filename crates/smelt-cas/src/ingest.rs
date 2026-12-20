//! Cargo graph ingestion: the unit DAG parsed by content, never by cargo.
//!
//! §1.4 `smelt build`, step 2 of `docs/ARCHITECTURE.md`:
//!
//! > "ingest crate graph: parse Cargo.lock + workspace manifests by CONTENT
//! >  (never run cargo). Build unit DAG (package × profile × target)."
//!
//! §2.1 "Cargo metadata/graph ingestion without running Cargo builds":
//!
//! > "We parse `Cargo.lock` (the resolved graph) and the workspace
//! >  `Cargo.toml`s by content. The unit graph is `package × profile ×
//! >  target`; features fold into the unit identity. We never invoke
//! >  `cargo build` — Cargo remains the user's command."
//!
//! [`Graph::ingest`] is that step. [`Lockfile`] carries the resolved package
//! graph; [`Manifest`] carries a workspace member's targets and the feature
//! requests its dependency declarations make. The result is a [`Unit`] per
//! `package × profile × target` the workspace builds — every resolved
//! external package's lib unit, plus each member's lib/bin/test/bench units —
//! with features folded into a domain-separated [`Key`]
//! ([`UNIT_KEY_LABEL`]), computed over the unit's semantic fields and its
//! dependency unit keys, so a reformatted or commented manifest ingests
//! byte-identically (the §3.6 edit-invariance reading for build inputs).
//!
//! Design decisions where the plan names a mechanism but not a rule:
//!
//! * **The lockfile is the edge source** (§2.1: "the resolved graph"): a
//!   unit's dependency edges are its package's resolved `Cargo.lock`
//!   dependencies. Manifest dependency declarations supply feature requests,
//!   and the normal/dev classification: dev-dependencies gate only
//!   [`TargetKind::Test`] and [`TargetKind::Bench`] units. A package with no
//!   manifest in the workspace (a transitive registry crate) treats every
//!   resolved dependency as normal.
//! * **Feature resolution is a closure-wide fixpoint** (W40): a package's
//!   enabled set is the union of the features every requester requests,
//!   plus `"default"` when any requester leaves default features on — or
//!   when nothing requested it (the workspace's own default-feature
//!   resolution) — expanded through each package's own `[features]` list
//!   until nothing changes: a plain name enables a declared feature (or
//!   names an optional dependency's implicit feature), `dep:x` activates
//!   the optional dependency with the implicit feature suppressed, `x/y`
//!   activates an optional `x` and requests `y` of it, and `x?/y` requests
//!   `y` of `x` only when `x` is enabled elsewhere (the weak-dep spelling).
//!   An optional dependency the resolution never activated gates no
//!   dependency edge, and a target whose `required-features` are not
//!   enabled is not a unit at all. A package the workspace carries no
//!   manifest of rides its requests and defaults alone — its own
//!   `[features]` section is a manifest byte the graph's inputs do not
//!   carry (the driver reads the resolved registry trees for that half).
//!   The resolved set folds into the unit key; the driver spells it into
//!   the rustc argv (`--cfg feature="…"`) and the record's `Flags` read.
//! * **One lib per package**: a manifest's `[lib]` target (any name) replaces
//!   the default-named lib unit the lockfile implies; cargo builds exactly
//!   one lib per package. The `[lib]` `path` override rides the target spec
//!   (W35) so the driver ingests the source root the manifest names.
//! * **The edition is a per-manifest fact** (W35): a manifest's
//!   `[package].edition` folds into the unit key — a manifest that moves
//!   editions lands in a new generation. A package the workspace carries no
//!   manifest of builds under cargo's 2015 default at ingest time; the
//!   driver compiles it under the edition its resolved manifest declares
//!   and folds that edition into the record's `Flags` read.
//! * **Unit keys are topological**: a unit's key covers its dependency unit
//!   keys, computed post-order. A cyclic graph is [`Error::Ingest`] — cargo
//!   rejects cyclic lib dependencies too; the build-script and proc-macro
//!   host cycles it allows are not modeled here.
//! * **Everything is a pure function of the bytes**: no path is read, no
//!   process is spawned, no environment is consulted — the module cannot
//!   invoke cargo even accidentally.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::Error;
use crate::format::Key;

/// The domain label every unit key is hashed under, so a unit key can never
/// alias a blob, read-list, or compile key hashed from the same fields.
pub const UNIT_KEY_LABEL: &str = "smelt unit 1";

/// The build profile axis of the unit graph (§1.4: `package × profile ×
/// target`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Profile {
    /// The dev profile: debug assertions, `-O0`-class codegen.
    Dev = 0,
    /// The release profile: the optimized tier.
    Release = 1,
}

impl Profile {
    /// Numeric discriminant written into the unit key.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Dev),
            1 => Some(Self::Release),
            _ => None,
        }
    }

    /// The cargo profile name this axis value stands for.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Release => "release",
        }
    }
}

/// The cargo target axis of the unit graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum TargetKind {
    /// The package library.
    Lib = 0,
    /// A `[[bin]]` executable target.
    Bin = 1,
    /// A `[[test]]` integration-test target.
    Test = 2,
    /// A `[[bench]]` target.
    Bench = 3,
}

impl TargetKind {
    /// Numeric discriminant written into the unit key.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Lib),
            1 => Some(Self::Bin),
            2 => Some(Self::Test),
            3 => Some(Self::Bench),
            _ => None,
        }
    }

    /// The section name this target kind is declared under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lib => "lib",
            Self::Bin => "bin",
            Self::Test => "test",
            Self::Bench => "bench",
        }
    }
}

/// The per-manifest Rust edition a package's units compile under (§1.4: the
/// unit DAG is `package × profile × target` and the manifest's `edition`
/// folds into the unit identity — W35). Cargo's rule is the one this parser
/// mirrors: a manifest that omits `edition` builds under 2015.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Edition {
    /// The 2015 edition — cargo's default when a manifest omits `edition`.
    E2015 = 0,
    /// The 2018 edition.
    E2018 = 1,
    /// The 2021 edition.
    E2021 = 2,
    /// The 2024 edition.
    E2024 = 3,
}

impl Edition {
    /// Numeric discriminant written into the unit key and the graph record.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::E2015),
            1 => Some(Self::E2018),
            2 => Some(Self::E2021),
            3 => Some(Self::E2024),
            _ => None,
        }
    }

    /// The manifest spelling this edition value stands for (`"2015"`…).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::E2015 => "2015",
            Self::E2018 => "2018",
            Self::E2021 => "2021",
            Self::E2024 => "2024",
        }
    }

    /// The edition a manifest string declares. An unknown spelling is
    /// `None` — the caller refuses rather than guessing a compile the
    /// manifest never named.
    #[must_use]
    pub fn from_manifest(value: &str) -> Option<Self> {
        match value {
            "2015" => Some(Self::E2015),
            "2018" => Some(Self::E2018),
            "2021" => Some(Self::E2021),
            "2024" => Some(Self::E2024),
            _ => None,
        }
    }
}

/// The dependency kind a manifest declares: normal dependencies gate every
/// unit of their dependent; dev-dependencies gate only test and bench units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum DepKind {
    /// A `[dependencies]` entry.
    Normal = 0,
    /// A `[dev-dependencies]` entry.
    Dev = 1,
}

impl DepKind {
    /// Numeric discriminant.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// One resolved package from `Cargo.lock` (§2.1: "the resolved graph").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockPackage {
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Registry or path source, as the lockfile records it.
    pub source: Option<String>,
    /// The resolved dependencies, as lockfile dependency strings parse.
    pub dependencies: Vec<LockDependency>,
}

/// One dependency edge from a resolved package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockDependency {
    /// Dependency package name.
    pub name: String,
    /// The version the lockfile pins, when the string records one.
    pub version: Option<String>,
}

/// The parsed `Cargo.lock`: the resolved package graph, read by content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lockfile {
    /// The lockfile's `version` field; 3 when an older lock omits it.
    pub version: u32,
    /// Every resolved package, in lockfile order.
    pub packages: Vec<LockPackage>,
}

/// One target a manifest declares: its cargo kind, its name, the source
/// path it overrides (W35), the proc-macro flag (W36's boundary
/// classification reads it), and the `required-features` gate (W40 — a
/// target whose requirements the resolved feature set does not enable is
/// not a unit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetSpec {
    /// The target's cargo kind.
    pub kind: TargetKind,
    /// The target's name.
    pub name: String,
    /// The declared `path` override, spelled as the manifest writes it
    /// (relative to the package root). `None` is cargo's default layout —
    /// `src/lib.rs` for a lib, `src/bin/<name>.rs` for a bin, and so on.
    /// The driver ingests the target's source tree from this root.
    pub path: Option<String>,
    /// Whether the target compiles as a compiler proc-macro (`[lib]
    /// proc-macro = true`). A crate whose lib carries the flag refuses the
    /// normal lib path honestly — the §3.1 host-dylib pass is its route.
    pub proc_macro: bool,
    /// The target's `required-features`: every one must be in the
    /// package's resolved feature set for the target to be a unit (cargo
    /// skips the target otherwise, it never errors).
    pub required_features: BTreeSet<String>,
}

/// One entry of a `[features]` value list — the spellings cargo's feature
/// syntax names. The plain form enables a declared feature (or, when the
/// name matches an optional dependency, its implicit feature); the `dep:`
/// form activates the optional dependency without exposing the implicit
/// feature; the `x/y` form activates an optional `x` and requests `y` of
/// it; the `x?/y` form requests `y` of `x` only when `x` is enabled
/// elsewhere (cargo's weak-dep spelling).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeatureDep {
    /// A plain feature name.
    Feature(String),
    /// `dep:x`: the optional dependency `x` activates; the implicit
    /// feature `x` is suppressed.
    OptionalDep(String),
    /// `x/y`: the feature `y` of the dependency `x`; an optional `x`
    /// activates.
    DepFeature {
        /// The dependency the feature request lands on.
        dep: String,
        /// The feature of that dependency the request asks for.
        feature: String,
    },
    /// `x?/y`: the feature `y` of `x`, only when `x` is already enabled.
    WeakFeature {
        /// The dependency whose feature is weakly requested.
        dep: String,
        /// The weakly requested feature.
        feature: String,
    },
}

impl FeatureDep {
    /// Parses one `[features]` entry (or one dependency declaration's
    /// `features` entry — cargo allows the same spellings there) into its
    /// semantic shape.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        if let Some(dep) = raw.strip_prefix("dep:") {
            return Self::OptionalDep(dep.to_string());
        }
        if let Some((dep, feature)) = raw.split_once('/') {
            return match dep.strip_suffix('?') {
                Some(weak) => Self::WeakFeature {
                    dep: weak.to_string(),
                    feature: feature.to_string(),
                },
                None => Self::DepFeature {
                    dep: dep.to_string(),
                    feature: feature.to_string(),
                },
            };
        }
        Self::Feature(raw.to_string())
    }
}

/// Whether one `[target."…"]` predicate matches the host the build
/// compiles for. The table key is either an explicit target triple or a
/// `cfg(…)` expression over the target facts; the evaluation answers the
/// keys cargo evaluates for the host triple (`cfg(unix)`, `cfg(windows)`,
/// `cfg(target_os = "…")`, `cfg(all(…))`, `cfg(any(…))`, `cfg(not(…))`).
/// An unknown predicate answers `false` — a predicate this evaluator
/// cannot read never silently pulls a dependency in; it may only leave one
/// out, and the closure ruling names the shape when that matters.
#[must_use]
pub fn cfg_matches(predicate: &str) -> bool {
    match predicate
        .strip_prefix("cfg(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        None => predicate == host_triple(),
        Some(expr) => eval_cfg_expr(expr),
    }
}

/// The host triple the driver's own sessions compile for, composed from
/// the process's compile-time target facts the same way rustc spells them.
fn host_triple() -> &'static str {
    // x86_64-unknown-linux-gnu is the triple this engine's own sessions
    // build on (std::env::consts pins arch and OS; the vendor and env
    // derive from them for the triples the sandbox class runs on).
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        ("x86_64", "windows") => "x86_64-pc-windows-msvc",
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "macos") => "x86_64-apple-darwin",
        _ => "unknown-target",
    }
}

/// One `cfg(…)` expression's truth over the host target facts: the grammar
/// cargo's table keys spell (`all(…)`, `any(…)`, `not(…)`, a bare family
/// name, a `key = "value"` pair).
fn eval_cfg_expr(expr: &str) -> bool {
    let expr = expr.trim();
    if let Some(inner) = expr
        .strip_prefix("all(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return inner.split(',').all(eval_cfg_expr);
    }
    if let Some(inner) = expr
        .strip_prefix("any(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return inner.split(',').any(eval_cfg_expr);
    }
    if let Some(inner) = expr
        .strip_prefix("not(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return !eval_cfg_expr(inner);
    }
    if expr == "any()" {
        return false;
    }
    cfg_leaf(expr)
}

/// One bare cfg leaf: a family name (`unix`, `windows`) or a `key = "value"`
/// pair over the target facts.
fn cfg_leaf(expr: &str) -> bool {
    let expr = expr.trim();
    let Some((key, value)) = expr.split_once('=') else {
        return match expr {
            "unix" => std::env::consts::FAMILY == "unix",
            "windows" => std::env::consts::OS == "windows",
            // A bare identifier that is not a family (a feature-like cfg
            // such as `crossbeam_loom`) is never true of the host target.
            _ => false,
        };
    };
    let key = key.trim();
    let value = value.trim().trim_matches('"');
    match key {
        "target_os" => std::env::consts::OS == value,
        "target_arch" => std::env::consts::ARCH == value,
        "target_family" => {
            value == std::env::consts::FAMILY
                || (value == "windows" && std::env::consts::OS == "windows")
        }
        "target_env" => target_env() == value,
        "target_vendor" => host_triple().split('-').nth(1) == Some(value),
        "target_pointer_width" => match std::env::consts::ARCH {
            "x86_64" | "aarch64" | "powerpc64" | "s390x" | "riscv64gc" | "loongarch64" => {
                value == "64"
            }
            "x86" | "arm" | "riscv32" => value == "32",
            _ => false,
        },
        // A `feature(…)`/`version(…)` predicate never gates a target table
        // the driver folds; answering false keeps the closure honest.
        _ => false,
    }
}

/// The host's target env: the ABI suffix cargo bakes into the triple,
/// derived from the shared-library suffix the process carries.
fn target_env() -> &'static str {
    match std::env::consts::DLL_SUFFIX {
        ".dll" => "msvc",
        _ => "gnu",
    }
}

/// One dependency declaration a manifest makes, with the feature request it
/// carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepSpec {
    /// The dependency's real package name (after a `package = "…"` rename).
    pub name: String,
    /// The name the manifest's dependency table spells (the key, before a
    /// `package = "…"` rename) — an optional dependency's implicit feature
    /// is named after it, exactly as cargo names it.
    pub declared_name: String,
    /// The version requirement, when the declaration records one.
    pub version_request: Option<String>,
    /// Features the declaration requests (plain and `name/feature` forms).
    pub features: BTreeSet<String>,
    /// Whether the declaration leaves default features enabled. Cargo's
    /// default is `true`.
    pub default_features: bool,
    /// Whether the declaration is `optional = true` — the dependency gates
    /// a unit's edge only when the feature resolution activates it (W40).
    pub optional: bool,
    /// The declared `path` override (W41): a checkout-local dependency's
    /// directory, spelled as the manifest writes it. A closure that carries
    /// two versions of one package resolves each unit's source through the
    /// declaring member's path — the lock names the versions, the
    /// declarations name the trees.
    pub path: Option<String>,
    /// Which section declared this dependency.
    pub kind: DepKind,
    /// W49: the `[target."…"]` table's predicate the declaration sits under
    /// (`cfg(unix)`, `cfg(windows)`, an explicit triple), when one does. The
    /// parser records the raw key; the consumer evaluates it against the
    /// host the build compiles for ([`cfg_matches`]) — cargo folds a
    /// target-gated dependency into the closure only when the predicate
    /// matches the target triple, and a gate the parser ignored silently
    /// dropped the `--extern` the compile needed (`memmap2`'s `cfg(unix)`
    /// `libc`).
    pub cfg: Option<String>,
}

/// The parsed workspace manifest: one member's targets and feature requests,
/// read by content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The `[package].name` the manifest declares.
    pub package: String,
    /// The `[package].version` the manifest declares.
    pub version: String,
    /// The `[package].edition` the manifest declares; cargo's default
    /// (2015) when it omits the field.
    pub edition: Edition,
    /// The targets the manifest declares. A manifest that declares no target
    /// at all implies the default lib target.
    pub targets: Vec<TargetSpec>,
    /// The dependency declarations, normal and dev, in declaration order.
    pub dependencies: Vec<DepSpec>,
    /// The feature names the `[features]` section declares (its keys).
    pub declared_features: BTreeSet<String>,
    /// The `[features]` section's values (W40): every declared feature's
    /// own dependency list, parsed into the [`FeatureDep`] shapes the
    /// resolver expands.
    pub feature_deps: BTreeMap<String, Vec<FeatureDep>>,
    /// W49: the FILE fact the content-only parser cannot see, set by the
    /// fs-aware layer (`with_discovered_bins`/`sync_implicit_lib`) when the
    /// package owns no `src/lib.rs` — the parser's implicit default lib was
    /// a phantom and the lock row's lib unit is skipped. A manifest the
    /// fs-aware layer never touched (a content-only test fixture) keeps the
    /// implicit lib the lock row names.
    pub bin_only: bool,
}

/// One build unit: the `package × profile × target` triple with its folded
/// feature set, its content key, and its dependency unit indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    /// Package name.
    pub package: String,
    /// Package version.
    pub version: String,
    /// Build profile.
    pub profile: Profile,
    /// Target kind.
    pub kind: TargetKind,
    /// Target name (a lib unit is named after its lib target).
    pub name: String,
    /// The edition the package's manifest declares (cargo's 2015 default
    /// for a package the workspace carries no manifest of — W35). The unit
    /// key folds it, so a manifest that moves editions lands in a new
    /// generation instead of serving a record compiled under the old one.
    pub edition: Edition,
    /// The effective feature set folded from every workspace requester.
    pub features: BTreeSet<String>,
    /// The unit's content key: [`UNIT_KEY_LABEL`] over the semantic fields and
    /// the dependency unit keys, computed post-order.
    pub key: Key,
    /// Indices of the dependency units this unit's FE gates on.
    pub deps: Vec<usize>,
}

/// The unit DAG: every `package × profile × target` unit the workspace
/// builds, with folded features and dependency edges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    units: Vec<Unit>,
    workspace: Vec<usize>,
}

/// Splits a lockfile dependency string — `"tinyvec"`, `"tinyvec 1.6.0"`, or
/// `"tinyvec 1.6.0 (registry+…)"` — into its name and optional version.
fn parse_lock_dependency(raw: &str) -> LockDependency {
    let mut fields = raw.split_whitespace();
    let name = fields.next().unwrap_or_default().to_string();
    let version = fields
        .next()
        .filter(|field| field.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .map(str::to_string);
    LockDependency { name, version }
}

fn table_string(table: &toml::Table, field: &str) -> Option<String> {
    table
        .get(field)
        .and_then(toml::Value::as_str)
        .map(str::to_string)
}

fn parse_dependency_value(
    key: &str,
    value: &toml::Value,
    kind: DepKind,
    cfg: Option<&str>,
) -> DepSpec {
    let mut spec = DepSpec {
        name: key.to_string(),
        declared_name: key.to_string(),
        version_request: None,
        features: BTreeSet::new(),
        default_features: true,
        optional: false,
        path: None,
        kind,
        cfg: cfg.map(str::to_owned),
    };
    match value {
        toml::Value::String(request) => spec.version_request = Some(request.clone()),
        toml::Value::Table(decl) => {
            // A `package = "…"` rename: the real name the lockfile resolves.
            if let Some(real) = table_string(decl, "package") {
                spec.name = real;
            }
            spec.version_request = table_string(decl, "version");
            if let Some(features) = decl.get("features").and_then(toml::Value::as_array) {
                for feature in features {
                    if let Some(feature) = feature.as_str() {
                        spec.features.insert(feature.to_string());
                    }
                }
            }
            if let Some(defaults) = decl.get("default-features").and_then(toml::Value::as_bool) {
                spec.default_features = defaults;
            }
            spec.optional = decl
                .get("optional")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            spec.path = table_string(decl, "path");
        }
        _ => {}
    }
    spec
}

/// Folds one dependency declaration's `features` list into the resolver's
/// request map. Cargo allows the same spellings in a declaration as in a
/// `[features]` list: a plain name requests a feature of the package the
/// declaration names; `dep:x` activates the declaring package's own
/// optional dependency `x`; `x/y` requests `y` of `x`; `x?/y` rides the
/// same weak rule — the resolver fires it only when `x` is enabled
/// elsewhere. Every request lands on the (package, version) row the
/// declaring manifest's own declaration pins — two versions of one name
/// take each their own requests (the W41 keying).
fn fold_declaration_features(
    owner: &Pkg,
    manifest: &Manifest,
    dep: &DepSpec,
    lock: &Lockfile,
    requests: &mut BTreeMap<Pkg, FeatureRequests>,
    activations: &mut BTreeMap<Pkg, BTreeSet<String>>,
) {
    for feature in &dep.features {
        match FeatureDep::parse(feature) {
            FeatureDep::Feature(name) => {
                requests
                    .entry(dep_target_of(
                        lock,
                        &dep.name,
                        dep.version_request.as_deref(),
                    ))
                    .or_default()
                    .features
                    .insert(name);
            }
            FeatureDep::OptionalDep(own) => {
                activations.entry(owner.clone()).or_default().insert(own);
            }
            FeatureDep::DepFeature {
                dep: other,
                feature,
            }
            | FeatureDep::WeakFeature {
                dep: other,
                feature,
            } => {
                // The spelled dep's own declaration pins its version (the
                // same-dep spelling rides the current declaration's pin).
                let pin = if other == dep.name {
                    dep.version_request.clone()
                } else {
                    manifest
                        .dependencies
                        .iter()
                        .find(|spec| spec.name == *other)
                        .and_then(|spec| spec.version_request.clone())
                };
                requests
                    .entry(dep_target_of(lock, other.as_str(), pin.as_deref()))
                    .or_default()
                    .features
                    .insert(feature);
            }
        }
    }
}

/// The (package, version) row one declaration toward `name` requests: the
/// pinning version requirement selects the row when the closure carries two
/// versions of the name (the W41 rule); an unpinned declaration resolves
/// the name's single row. A declaration the lock does not resolve falls to
/// the bare name — the request is meaningless toward a row the closure
/// does not carry, and the unit validation refuses an inconsistent
/// workspace later.
fn dep_target_of(lock: &Lockfile, name: &str, version_request: Option<&str>) -> Pkg {
    let resolve = |version: Option<&str>| {
        resolve_lock(
            lock,
            &LockDependency {
                name: name.to_string(),
                version: version.map(str::to_string),
            },
        )
        .map(|index| {
            let row = &lock.packages[index];
            (row.name.clone(), row.version.clone())
        })
    };
    resolve(version_request)
        .or_else(|_| resolve(None))
        .unwrap_or_else(|_| (name.to_string(), String::new()))
}

/// The feature requests every workspace manifest makes for one package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FeatureRequests {
    /// Every requested feature, across all requesters.
    features: BTreeSet<String>,
    /// Whether any requester leaves default features enabled.
    default_on: bool,
    /// Whether any requester named this package at all.
    requested: bool,
}

impl Lockfile {
    /// Parses a `Cargo.lock` by content. The resolved `[[package]]` entries
    /// become [`LockPackage`]s in lockfile order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ingest`] when the bytes are not UTF-8, not a TOML
    /// document, or a `[[package]]` entry lacks its `name` or `version`.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| Error::Ingest("lockfile is not UTF-8".to_string()))?;
        let root: toml::Table = toml::from_str(text)
            .map_err(|err| Error::Ingest(format!("lockfile failed to parse: {err}")))?;
        let version = root
            .get("version")
            .and_then(toml::Value::as_integer)
            .unwrap_or(3);
        let mut packages = Vec::new();
        if let Some(entries) = root.get("package").and_then(toml::Value::as_array) {
            for entry in entries {
                let Some(table) = entry.as_table() else {
                    return Err(Error::Ingest(
                        "lockfile package entry is not a table".to_string(),
                    ));
                };
                let name = table_string(table, "name")
                    .ok_or_else(|| Error::Ingest("lockfile package has no name".to_string()))?;
                let version = table_string(table, "version").ok_or_else(|| {
                    Error::Ingest(format!("lockfile package {name} has no version"))
                })?;
                let source = table_string(table, "source");
                let mut dependencies = Vec::new();
                if let Some(deps) = table.get("dependencies").and_then(toml::Value::as_array) {
                    for dep in deps {
                        let Some(raw) = dep.as_str() else {
                            return Err(Error::Ingest(format!(
                                "lockfile package {name} has a non-string dependency"
                            )));
                        };
                        dependencies.push(parse_lock_dependency(raw));
                    }
                }
                packages.push(LockPackage {
                    name,
                    version,
                    source,
                    dependencies,
                });
            }
        }
        Ok(Self {
            version: u32::try_from(version).unwrap_or(u32::MAX),
            packages,
        })
    }
}

impl Manifest {
    /// Parses one workspace manifest by content.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ingest`] when the bytes are not UTF-8, not a TOML
    /// document, or `[package]` lacks `name` or `version`; a declared
    /// target whose `path` has no file stem to derive a `[[bin]]`-style
    /// name from is also an error, and so is an `[package].edition` value
    /// outside 2015/2018/2021/2024 — the compile axis would otherwise be
    /// guessed.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| Error::Ingest("manifest is not UTF-8".to_string()))?;
        let root: toml::Table = toml::from_str(text)
            .map_err(|err| Error::Ingest(format!("manifest failed to parse: {err}")))?;
        let package_table = root
            .get("package")
            .and_then(toml::Value::as_table)
            .ok_or_else(|| Error::Ingest("manifest has no [package] table".to_string()))?;
        let package = table_string(package_table, "name")
            .ok_or_else(|| Error::Ingest("manifest [package] has no name".to_string()))?;
        let version = table_string(package_table, "version")
            .ok_or_else(|| Error::Ingest(format!("manifest [package] {package} has no version")))?;
        // The per-manifest edition (W35): the declared value, or cargo's
        // 2015 default when the field is absent. An unknown spelling is an
        // error — guessing a compile the manifest never named is the
        // missing-input bug.
        let edition = match table_string(package_table, "edition") {
            Some(value) => Edition::from_manifest(&value).ok_or_else(|| {
                Error::Ingest(format!(
                    "manifest [package] {package} declares an unknown edition {value:?} — \
                     the parser reads 2015/2018/2021/2024 only"
                ))
            })?,
            None => Edition::E2015,
        };

        let targets = parse_targets(&package, &root)?;
        let mut dependencies = Vec::new();
        for (section, kind) in [
            ("dependencies", DepKind::Normal),
            ("dev-dependencies", DepKind::Dev),
        ] {
            if let Some(deps) = root.get(section).and_then(toml::Value::as_table) {
                for (name, value) in deps {
                    dependencies.push(parse_dependency_value(name, value, kind, None));
                }
            }
        }
        // W49: the target-gated dependency tables. The parser records each
        // declaration's `[target."…"]` predicate verbatim; the consumers
        // evaluate it against the host the build compiles for
        // ([`cfg_matches`]) — the edge gate, the resolver's request set, and
        // the declared-path map all fold a target-gated dependency in only
        // when its predicate matches, exactly as cargo does. Build
        // dependencies are the named W44 boundary (the build-script
        // machinery owns them) and stay unparsed here.
        if let Some(targets) = root.get("target").and_then(toml::Value::as_table) {
            for (predicate, subtable) in targets {
                let Some(subtable) = subtable.as_table() else {
                    return Err(Error::Ingest(format!(
                        "manifest [package] {package}: [target.{predicate}] is not a table"
                    )));
                };
                for (section, kind) in [
                    ("dependencies", DepKind::Normal),
                    ("dev-dependencies", DepKind::Dev),
                ] {
                    if let Some(deps) = subtable.get(section).and_then(toml::Value::as_table) {
                        for (name, value) in deps {
                            dependencies.push(parse_dependency_value(
                                name,
                                value,
                                kind,
                                Some(predicate),
                            ));
                        }
                    }
                }
            }
        }

        let mut declared_features = BTreeSet::new();
        let mut feature_deps = BTreeMap::new();
        if let Some(features) = root.get("features").and_then(toml::Value::as_table) {
            for (name, value) in features {
                declared_features.insert(name.clone());
                let Some(entries) = value.as_array() else {
                    return Err(Error::Ingest(format!(
                        "manifest [package] {package}: feature {name} is not an array"
                    )));
                };
                let mut list = Vec::new();
                for entry in entries {
                    let Some(raw) = entry.as_str() else {
                        return Err(Error::Ingest(format!(
                            "manifest [package] {package}: feature {name} carries a \
                             non-string entry"
                        )));
                    };
                    list.push(FeatureDep::parse(raw));
                }
                feature_deps.insert(name.clone(), list);
            }
        }

        Ok(Self {
            package,
            version,
            edition,
            targets,
            dependencies,
            declared_features,
            feature_deps,
            bin_only: false,
        })
    }
}

/// A target's `required-features` list, or empty when the target omits it.
fn required_features_of(table: &toml::Table) -> BTreeSet<String> {
    table
        .get("required-features")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The targets one manifest declares: the `[lib]` (its `proc-macro` flag
/// and `required-features` ride the spec), every `[[bin]]`/`[[test]]`/
/// `[[bench]]` entry, and cargo's implicit default lib when no target
/// section exists at all.
///
/// # Errors
///
/// Returns [`Error::Ingest`] when a `[[section]]` entry is not a table or
/// a target's path has no file stem to derive a name from.
fn parse_targets(package: &str, root: &toml::Table) -> Result<Vec<TargetSpec>, Error> {
    let mut targets = Vec::new();
    if let Some(lib) = root.get("lib").and_then(toml::Value::as_table) {
        let (name, path) = target_decl(lib, "lib", package)?;
        targets.push(TargetSpec {
            kind: TargetKind::Lib,
            proc_macro: lib
                .get("proc-macro")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false),
            name,
            path,
            required_features: required_features_of(lib),
        });
    }
    for (field, kind) in [
        ("bin", TargetKind::Bin),
        ("test", TargetKind::Test),
        ("bench", TargetKind::Bench),
    ] {
        if let Some(entries) = root.get(field).and_then(toml::Value::as_array) {
            for entry in entries {
                let Some(table) = entry.as_table() else {
                    return Err(Error::Ingest(format!(
                        "manifest {package} declares a non-table [[{field}]] entry"
                    )));
                };
                let (name, path) = target_decl(table, field, package)?;
                targets.push(TargetSpec {
                    kind,
                    proc_macro: false,
                    name,
                    path,
                    required_features: required_features_of(table),
                });
            }
        }
    }
    if targets.is_empty() {
        // No target section at all: cargo's implicit default lib.
        targets.push(TargetSpec {
            kind: TargetKind::Lib,
            proc_macro: false,
            name: package.to_owned(),
            path: None,
            required_features: BTreeSet::new(),
        });
    }
    Ok(targets)
}

/// A target's name and declared `path` override, by cargo's naming rules:
/// the explicit `name` wins; a `[[bin]]`/`[[test]]`/`[[bench]]` with a
/// `path` but no name takes the path's stem; a `[lib]` takes the package
/// name even when a `path` is declared. The `path` value rides the spec
/// when declared (W35's `[lib] path` support — the driver ingests the
/// source tree the override points at).
///
/// # Errors
///
/// Returns [`Error::Ingest`] when the target's path has no file stem to
/// derive a name from.
fn target_decl(
    table: &toml::Table,
    section: &str,
    package: &str,
) -> Result<(String, Option<String>), Error> {
    let path = table_string(table, "path");
    if let Some(name) = table_string(table, "name") {
        return Ok((name, path));
    }
    if let Some(path) = &path {
        if section != "lib" {
            let stem = std::path::Path::new(path)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .ok_or_else(|| {
                    Error::Ingest(format!(
                        "manifest [package] {package}: [[{section}]] path {path:?} has no \
                         file stem"
                    ))
                })?;
            return Ok((stem.to_string(), Some(path.clone())));
        }
        // [lib]: cargo names the lib after the package even when the path
        // override moves the root.
        return Ok((package.to_owned(), Some(path.clone())));
    }
    Ok((package.to_owned(), None))
}

/// The sorted, `\u{1f}`-joined feature set a unit's key hashes.
fn features_part(features: &BTreeSet<String>) -> String {
    features.iter().cloned().collect::<Vec<_>>().join("\u{1f}")
}

/// The (package, version) identity every workspace fact keys under — the
/// W41 shape the ingest now carries end to end: a closure may resolve two
/// versions of one package, and each version's manifest facts (its
/// `[features]` model, its lib name, its edition, the requests toward it)
/// are its own, never the other version's.
type Pkg = (String, String);

/// Manifest facts the ingestion collects before any unit exists: the feature
/// requests every manifest makes, the feature model each manifest declares
/// (its `[features]` values and optional dependencies), the `[lib]` names
/// that replace default-named lib units, the declared editions, and the
/// manifests indexed by (package, version).
struct Workspace<'a> {
    requests: BTreeMap<Pkg, FeatureRequests>,
    /// The optional dependencies the declarations' own `dep:x` spellings
    /// activate — the resolver's activated-set seed.
    activations: BTreeMap<Pkg, BTreeSet<String>>,
    /// The dependencies each manifest declares `optional = true`, keyed by
    /// the declaring package and named after the declared key (an optional
    /// dependency's implicit feature is named after it).
    optional_of: BTreeMap<Pkg, BTreeSet<String>>,
    /// The implicit feature names: optional dependencies whose implicit
    /// feature survives — `dep:x` used anywhere in the manifest's
    /// `[features]` suppresses `x`'s implicit feature (cargo's rule).
    implicit_of: BTreeMap<Pkg, BTreeSet<String>>,
    /// Each manifest's own `[features]` values, keyed by package then
    /// feature name.
    feature_deps_of: BTreeMap<Pkg, BTreeMap<String, Vec<FeatureDep>>>,
    /// The feature names each manifest declares (its `[features]` keys).
    declared_of: BTreeMap<Pkg, BTreeSet<String>>,
    lib_names: BTreeMap<Pkg, String>,
    editions: BTreeMap<Pkg, Edition>,
    manifest_of: BTreeMap<Pkg, &'a Manifest>,
}

impl<'a> Workspace<'a> {
    /// Collects the workspace facts from the manifests. Two manifests
    /// declaring one (package, version) are an error — the unit axis would
    /// be ambiguous. Two versions of one package are the W41 shape the
    /// ingest carries: each version's manifest joins under its own
    /// (package, version) key, its facts its own.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ingest`] when two manifests declare one
    /// (package, version), or when a declaration's resolved feature target
    /// cannot answer (through [`fold_declaration_features`]'s resolution).
    fn collect(lock: &Lockfile, manifests: &'a [Manifest]) -> Result<Self, Error> {
        let mut requests: BTreeMap<Pkg, FeatureRequests> = BTreeMap::new();
        let mut activations: BTreeMap<Pkg, BTreeSet<String>> = BTreeMap::new();
        let mut optional_of: BTreeMap<Pkg, BTreeSet<String>> = BTreeMap::new();
        let mut implicit_of: BTreeMap<Pkg, BTreeSet<String>> = BTreeMap::new();
        let mut feature_deps_of: BTreeMap<Pkg, BTreeMap<String, Vec<FeatureDep>>> = BTreeMap::new();
        let mut declared_of: BTreeMap<Pkg, BTreeSet<String>> = BTreeMap::new();
        let mut lib_names: BTreeMap<Pkg, String> = BTreeMap::new();
        let mut editions: BTreeMap<Pkg, Edition> = BTreeMap::new();
        let mut manifest_of: BTreeMap<Pkg, &Manifest> = BTreeMap::new();
        for manifest in manifests {
            let owner: Pkg = (manifest.package.clone(), manifest.version.clone());
            if manifest_of.insert(owner.clone(), manifest).is_some() {
                return Err(Error::Ingest(format!(
                    "two manifests declare package {} {}",
                    manifest.package, manifest.version
                )));
            }
            editions.insert(owner.clone(), manifest.edition);
            for spec in &manifest.targets {
                if spec.kind == TargetKind::Lib {
                    lib_names.insert(owner.clone(), spec.name.clone());
                }
            }
            declared_of.insert(owner.clone(), manifest.declared_features.clone());
            feature_deps_of.insert(owner.clone(), manifest.feature_deps.clone());
            let mut optional = BTreeSet::new();
            for dep in &manifest.dependencies {
                if let Some(predicate) = &dep.cfg
                    && !cfg_matches(predicate)
                {
                    continue;
                }
                // The declaration requests features of the row its own
                // version requirement pins — two versions of one name take
                // each their own requests (the W41 keying).
                let target: Option<Pkg> = resolve_lock(
                    lock,
                    &LockDependency {
                        name: dep.name.clone(),
                        version: dep.version_request.clone(),
                    },
                )
                .ok()
                .map(|index| {
                    let row = &lock.packages[index];
                    (row.name.clone(), row.version.clone())
                });
                let Some(target) = target else {
                    // A declaration the lock does not resolve (an optional
                    // dep the closure never enabled — cargo's own boundary)
                    // requests nothing; the unit validation refuses an
                    // inconsistent workspace later, never a guessed node.
                    continue;
                };
                let entry = requests.entry(target).or_default();
                entry.requested = true;
                entry.default_on |= dep.default_features;
                if dep.optional {
                    optional.insert(dep.declared_name.clone());
                }
                fold_declaration_features(
                    &owner,
                    manifest,
                    dep,
                    lock,
                    &mut requests,
                    &mut activations,
                );
            }
            // `dep:x` used anywhere in `[features]` suppresses the implicit
            // feature of the optional dependency `x`.
            let mut suppressed = BTreeSet::new();
            for list in manifest.feature_deps.values() {
                for dep in list {
                    if let FeatureDep::OptionalDep(name) = dep {
                        suppressed.insert(name.clone());
                    }
                }
            }
            let implicit: BTreeSet<String> = optional.difference(&suppressed).cloned().collect();
            implicit_of.insert(owner.clone(), implicit);
            optional_of.insert(owner, optional);
        }
        Ok(Self {
            requests,
            // The declaration-side `dep:x` spellings seed the resolver's
            // activated set.
            activations,
            optional_of,
            implicit_of,
            feature_deps_of,
            declared_of,
            lib_names,
            editions,
            manifest_of,
        })
    }

    /// The lib unit name `package` builds under: the manifest's `[lib]`
    /// name when one is declared, else the package name. Keyed
    /// (package, version): two versions of one package carry their own
    /// lib declarations.
    fn lib_name_of(&self, package: &Pkg) -> String {
        self.lib_names
            .get(package)
            .cloned()
            .unwrap_or_else(|| package.0.clone())
    }

    /// The edition `package`'s units compile under: the manifest's declared
    /// value, or cargo's 2015 default for a package the workspace carries
    /// no manifest of (a resolved external crate — its manifest is not a
    /// workspace byte, so the default is what the content rule can know;
    /// the driver folds the resolved manifest's true edition into the
    /// compile argv and the record's `Flags` read at build time). Keyed
    /// (package, version).
    fn edition_of(&self, package: &Pkg) -> Edition {
        self.editions
            .get(package)
            .copied()
            .unwrap_or(Edition::E2015)
    }
}

/// The feature resolution's result: each package's enabled feature set (the
/// unit key's fold and the argv's `--cfg feature="…"` spellings) and the
/// optional dependencies the resolution activated (the edge gate).
struct ResolvedFeatures {
    enabled: BTreeMap<Pkg, BTreeSet<String>>,
    activated: BTreeMap<Pkg, BTreeSet<String>>,
}

/// The W40 feature resolver: the enabled feature set per package, resolved
/// as a fixpoint over the whole closure. Requests seed from every
/// manifest's dependency declarations; a package's enabled set is its
/// requests plus `default` (when any requester leaves defaults on, or when
/// nothing requested it); each enabled feature expands through the
/// package's own `[features]` list — plain names, `dep:x`, `x/y`, and the
/// weak `x?/y` — until nothing changes anywhere.
///
/// # Errors
///
/// Returns [`Error::Ingest`] when a feature reference a manifest-carrying
/// package cannot answer (a name that is neither a declared feature nor an
/// optional dependency's implicit feature, or a `dep:` naming a dependency
/// that is not optional) — cargo errors on both, and the resolver refuses
/// the same missing-input way. Requests toward manifest-less packages
/// cannot be validated (their `[features]` sections are not inputs here)
/// and pass through.
fn resolve_features(lock: &Lockfile, workspace: &Workspace<'_>) -> Result<ResolvedFeatures, Error> {
    let requests = &workspace.requests;
    let mut enabled: BTreeMap<Pkg, BTreeSet<String>> = BTreeMap::new();
    let mut activated: BTreeMap<Pkg, BTreeSet<String>> = workspace.activations.clone();
    let mut pending: BTreeSet<Pkg> = BTreeSet::new();
    for package in &lock.packages {
        let key: Pkg = (package.name.clone(), package.version.clone());
        let seeded = match requests.get(&key) {
            Some(entry) => {
                let mut features = entry.features.clone();
                if entry.default_on {
                    features.insert("default".to_string());
                }
                features
            }
            None => BTreeSet::from(["default".to_string()]),
        };
        enabled.insert(key.clone(), seeded);
        pending.insert(key);
    }

    let mut state = Fixpoint {
        enabled: &mut enabled,
        activated: &mut activated,
        pending: &mut pending,
    };
    let mut rounds = 0_usize;
    while let Some(package) = state.pending.pop_first() {
        rounds += 1;
        if rounds > FEATURE_RESOLVE_ROUND_CAP {
            return Err(Error::Ingest(
                "feature resolution did not converge — the closure's [features] graph \
                 exceeds the expansion cap"
                    .to_string(),
            ));
        }
        let Some(model) = workspace.feature_deps_of.get(&package) else {
            continue;
        };
        let mut changed = false;
        // Snapshot: features the expansion adds re-queue the package, so
        // chains (`full` → `a` → `b`) settle over rounds.
        let snapshot: Vec<String> = state.enabled[&package].iter().cloned().collect();
        for feature in snapshot {
            let Some(list) = model.get(&feature) else {
                continue;
            };
            for dep in list {
                changed |= expand_feature(workspace, lock, &package, &feature, dep, &mut state)?;
            }
        }
        if changed {
            state.pending.insert(package);
        }
    }
    Ok(ResolvedFeatures { enabled, activated })
}

/// The feature resolver's fixpoint state: the enabled set per (package,
/// version), the activated optional-dep set, and the re-queue pending set —
/// one bundle the expansion helpers thread (the `HarvestInputs` bundling
/// precedent keeps the signatures under the argument-count threshold).
struct Fixpoint<'a> {
    enabled: &'a mut BTreeMap<Pkg, BTreeSet<String>>,
    activated: &'a mut BTreeMap<Pkg, BTreeSet<String>>,
    pending: &'a mut BTreeSet<Pkg>,
}

/// Expands one `[features]` entry of `package`'s enabled feature through
/// the resolver's fixpoint state, returning whether anything grew. The
/// state keys (package, version) — two versions of one package resolve
/// their feature sets independently (the W41 keying) — and a cross-package
/// request resolves its target through the declaring row's own dependency
/// specs, never a name guess.
///
/// # Errors
///
/// Returns [`Error::Ingest`] when the entry references something the
/// package's manifest cannot answer — a `dep:` naming a dependency that is
/// not optional, a feature name that is neither declared nor an optional
/// dependency's implicit feature, or a spelled dep the declaring row does
/// not declare.
fn expand_feature(
    workspace: &Workspace<'_>,
    lock: &Lockfile,
    package: &Pkg,
    feature: &str,
    dep: &FeatureDep,
    state: &mut Fixpoint<'_>,
) -> Result<bool, Error> {
    let mut changed = false;
    match dep {
        FeatureDep::Feature(name) => {
            ensure_known(workspace, package, name)?;
            // Naming an optional dependency as a feature is its
            // implicit-feature activation: the dependency gates its edge.
            if workspace
                .optional_of
                .get(package)
                .is_some_and(|optional| optional.contains(name))
            {
                changed |= state
                    .activated
                    .entry(package.clone())
                    .or_default()
                    .insert(name.clone());
            }
            changed |= state
                .enabled
                .get_mut(package)
                .expect("the package was seeded")
                .insert(name.clone());
        }
        FeatureDep::OptionalDep(own) => {
            if !workspace
                .optional_of
                .get(package)
                .is_some_and(|optional| optional.contains(own))
            {
                return Err(Error::Ingest(format!(
                    "package {}: feature {feature} spells dep:{own}, \
                     which is not an optional dependency of {}",
                    package.0, package.0
                )));
            }
            changed |= state
                .activated
                .entry(package.clone())
                .or_default()
                .insert(own.clone());
        }
        FeatureDep::DepFeature {
            dep: other,
            feature: wanted,
        } => {
            // `x/y` activates an optional `x` (with its implicit feature
            // when one exists) and requests `y` of it.
            if workspace
                .optional_of
                .get(package)
                .is_some_and(|optional| optional.contains(other))
            {
                changed |= state
                    .activated
                    .entry(package.clone())
                    .or_default()
                    .insert(other.clone());
                if workspace
                    .implicit_of
                    .get(package)
                    .is_some_and(|implicit| implicit.contains(other))
                {
                    changed |= state
                        .enabled
                        .get_mut(package)
                        .expect("the package was seeded")
                        .insert(other.clone());
                }
            }
            let target = spelled_dep_target(lock, package, other)?;
            changed |= request(workspace, &target, wanted, state)?;
        }
        FeatureDep::WeakFeature {
            dep: other,
            feature: wanted,
        } => {
            // The weak request fires only when `x` is enabled — by its
            // implicit feature or by a `dep:` activation.
            let on = state
                .enabled
                .get(package)
                .is_some_and(|set| set.contains(other))
                || state
                    .activated
                    .get(package)
                    .is_some_and(|set| set.contains(other));
            if on {
                let target = spelled_dep_target(lock, package, other)?;
                changed |= request(workspace, &target, wanted, state)?;
            }
        }
    }
    Ok(changed)
}

/// The (package, version) target one of the declaring row's feature
/// spellings names: the declaring row's own dependency spec for that name
/// pins the version (the W41 rule), and an unpinned spec resolves the
/// name's single row. The declaring row's spec set is the truth a spelled
/// dep can reference — a name the row never declares is a malformed
/// manifest, refused the way cargo refuses it.
///
/// # Errors
///
/// Returns [`Error::Ingest`] when the declaring row carries no dependency
/// spec for the spelled name, or the spec resolves no row.
fn spelled_dep_target(lock: &Lockfile, package: &Pkg, spelled: &str) -> Result<Pkg, Error> {
    let row = lock
        .packages
        .iter()
        .find(|row| row.name == package.0 && row.version == package.1)
        .ok_or_else(|| {
            Error::Ingest(format!(
                "package {} {} has no lockfile row — the feature expansion resolves the \
                 lock's rows",
                package.0, package.1
            ))
        })?;
    let spec = row
        .dependencies
        .iter()
        .find(|spec| spec.name == spelled)
        .ok_or_else(|| {
            Error::Ingest(format!(
                "package {} {} spells dep {spelled} in its [features], which its own \
                 dependency declarations never name — cargo refuses the same reference",
                package.0, package.1
            ))
        })?;
    resolve_lock(lock, spec).map(|index| {
        let target = &lock.packages[index];
        (target.name.clone(), target.version.clone())
    })
}

/// The expansion cap that keeps a malformed `[features]` cycle from
/// spinning the fixpoint forever (monotone growth converges far below it).
const FEATURE_RESOLVE_ROUND_CAP: usize = 4096;

/// Refuses a feature reference a manifest-carrying package cannot answer:
/// a name that is neither one of its declared features nor an optional
/// dependency's implicit feature. Cargo errors on the same reference.
///
/// # Errors
///
/// Returns [`Error::Ingest`] naming the package and the unknown feature.
fn ensure_known(workspace: &Workspace<'_>, package: &Pkg, name: &str) -> Result<(), Error> {
    let declared = workspace
        .declared_of
        .get(package)
        .is_some_and(|set| set.contains(name));
    let implicit = workspace
        .implicit_of
        .get(package)
        .is_some_and(|set| set.contains(name));
    if declared || implicit {
        return Ok(());
    }
    Err(Error::Ingest(format!(
        "package {}: the feature reference {name:?} matches no declared feature \
         and no optional dependency's implicit feature",
        package.0
    )))
}

/// Lands a cross-package feature request on `package` and re-queues it: the
/// target's enabled set grows by the request, and — when the target carries
/// a manifest — an unknown feature name is refused, the same missing-input
/// way a direct reference is. A request toward a manifest-less package
/// cannot be validated and passes through. The state keys (package,
/// version) — two versions of one package take each their own requests.
///
/// # Errors
///
/// Returns [`Error::Ingest`] through [`ensure_known`] for a target the
/// manifests carry.
fn request(
    workspace: &Workspace<'_>,
    package: &Pkg,
    feature: &str,
    state: &mut Fixpoint<'_>,
) -> Result<bool, Error> {
    if workspace.declared_of.contains_key(package) || workspace.implicit_of.contains_key(package) {
        ensure_known(workspace, package, feature)?;
    }
    let grown = state
        .enabled
        .get_mut(package)
        .expect("every lock package's set is seeded")
        .insert(feature.to_string());
    if grown {
        state.pending.insert(package.clone());
    }
    Ok(grown)
}

/// Resolves a dependency name (and optional exact pin) to the lock package
/// index; ambiguity without a pin is an error.
///
/// # Errors
///
/// Returns [`Error::Ingest`] when the name is not in the lockfile (the
/// resolved graph — nothing is guessed) or is ambiguous without a pin.
///
/// Public for the driver's W47 macro pre-pass: a proc-macro crate's own
/// registry dependencies resolve through this same lock edge (the W36/W44
/// pinned-cache resolution rides it recursively), never a name guess.
pub fn resolve_lock(lock: &Lockfile, dep: &LockDependency) -> Result<usize, Error> {
    let candidates: Vec<usize> = lock
        .packages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.name == dep.name)
        .map(|(i, _)| i)
        .collect();
    match candidates.as_slice() {
        [index] => Ok(*index),
        [] => Err(Error::Ingest(format!(
            "manifest depends on {}, which the lockfile does not resolve",
            dep.name
        ))),
        many => {
            let pinned = many.iter().copied().find(|i| {
                dep.version
                    .as_deref()
                    .is_some_and(|v| lock.packages[*i].version == v)
            });
            pinned.ok_or_else(|| {
                // W41: the refusal names every resolved version — the
                // neighbor-version planted control's teeth read it.
                let versions = many
                    .iter()
                    .map(|index| lock.packages[*index].version.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Error::Ingest(format!(
                    "lockfile resolves {} more than once ({versions}) and no pin selects one",
                    dep.name
                ))
            })
        }
    }
}

/// Every resolved package gets a lib unit per profile; manifest targets add
/// bin/test/bench units, and every declared dependency is validated against
/// the lockfile — an unresolved name is an error, never a guessed node.
/// W40: the features come from the resolver's fixpoint, and a target whose
/// `required-features` the resolved set does not enable is not a unit
fn build_units(
    lock: &Lockfile,
    manifests: &[Manifest],
    workspace: &Workspace<'_>,
    resolved: &ResolvedFeatures,
) -> Result<Vec<Unit>, Error> {
    let mut units: Vec<Unit> = Vec::new();
    for package in &lock.packages {
        let key: Pkg = (package.name.clone(), package.version.clone());
        // W49: a package whose carried manifest declares no lib target is a
        // bin-only package (the root `package` beside a `[workspace]` table,
        // ripgrep's `rg` shape) — the lock row's default lib unit would
        // compile a `src/lib.rs` the package does not own. The manifest's
        // targets are the truth; a package the closure carries no manifest
        // of (the registry's best-effort join) keeps the default.
        if workspace
            .manifest_of
            .get(&key)
            .is_some_and(|manifest| manifest.bin_only)
        {
            continue;
        }
        let features = resolved
            .enabled
            .get(&key)
            .cloned()
            .unwrap_or_else(|| BTreeSet::from(["default".to_string()]));
        let lib_name = workspace.lib_name_of(&key);
        let edition = workspace.edition_of(&key);
        for profile in [Profile::Dev, Profile::Release] {
            units.push(Unit {
                package: package.name.clone(),
                version: package.version.clone(),
                profile,
                kind: TargetKind::Lib,
                name: lib_name.clone(),
                edition,
                features: features.clone(),
                key: Key::from_bytes([0; 32]),
                deps: Vec::new(),
            });
        }
    }
    for manifest in manifests {
        // The member must be in the resolved graph; its units carry the
        // manifest's own version (the W41 keying: a closure may carry two
        // versions of one package, each with its own joined manifest — the
        // manifest's own version pins its row, never the first answering).
        resolve_lock(
            lock,
            &LockDependency {
                name: manifest.package.clone(),
                version: Some(manifest.version.clone()),
            },
        )?;
        // Every declared dependency must resolve too: the lockfile is the
        // resolved graph, so a manifest dependency it does not name is an
        // inconsistent workspace — an error, never a guessed node. A
        // registry package's dev-dependencies are cargo's own boundary —
        // cargo never resolves them for a library build, and the lock does
        // not carry them — so their validation rides the member rule.
        let member = !lock
            .packages
            .iter()
            .find(|row| row.name == manifest.package)
            .and_then(|row| row.source.as_deref())
            .is_some_and(|source| source.starts_with("registry"));
        for dep in &manifest.dependencies {
            if dep.kind == DepKind::Dev && !member {
                continue;
            }
            // W49: a target-gated declaration the host triple does not
            // match is out of this closure — the lock carries every
            // platform's rows, cargo validates only the target's.
            if let Some(predicate) = &dep.cfg
                && !cfg_matches(predicate)
            {
                continue;
            }
            // An optional dependency the lock never resolved is cargo's own
            // boundary, not an inconsistent workspace: cargo locks an
            // optional dep only when some feature set enables it, so a
            // manifest that declares one the closure does not carry (the
            // vendored cc's jobserver under the fixture's defaults) is out
            // of this closure — skipped, never a guessed node. An optional
            // dep the lock DOES carry validates like any other; its edge
            // still gates on the activation.
            if dep.optional && !lock.packages.iter().any(|row| row.name == dep.name) {
                continue;
            }
            // W41: the declaration's own version requirement pins the row
            // when the closure carries two versions of the name.
            resolve_lock(
                lock,
                &LockDependency {
                    name: dep.name.clone(),
                    version: dep.version_request.clone(),
                },
            )?;
        }
        let enabled = resolved
            .enabled
            .get(&(manifest.package.clone(), manifest.version.clone()))
            .cloned()
            .unwrap_or_default();
        for spec in &manifest.targets {
            if spec.kind == TargetKind::Lib {
                // The manifest's lib replaced the lock's lib unit above.
                continue;
            }
            if !spec
                .required_features
                .iter()
                .all(|feature| enabled.contains(feature))
            {
                continue;
            }
            for profile in [Profile::Dev, Profile::Release] {
                units.push(Unit {
                    package: manifest.package.clone(),
                    version: manifest.version.clone(),
                    profile,
                    kind: spec.kind,
                    name: spec.name.clone(),
                    edition: manifest.edition,
                    features: enabled.clone(),
                    key: Key::from_bytes([0; 32]),
                    deps: Vec::new(),
                });
            }
        }
    }
    Ok(units)
}

/// The gate names one unit's edges read: the manifest's declared normal
/// dependencies (a registry-sourced package's dev-dependencies never gate —
/// cargo never resolves them for a library build), or every lock dependency
/// when no manifest is carried.
fn gate_names_of<'m>(
    manifest: Option<&'m Manifest>,
    member: bool,
    package: &'m LockPackage,
) -> (Vec<&'m str>, Vec<&'m str>) {
    match manifest {
        Some(manifest) => {
            let mut normal = Vec::new();
            let mut dev = Vec::new();
            for dep in &manifest.dependencies {
                // W49: a target-gated declaration gates the edge only when
                // its predicate matches the host triple (memmap2's
                // `cfg(unix)` `libc` rides; its `cfg(windows)` twin does
                // not).
                if let Some(predicate) = &dep.cfg
                    && !cfg_matches(predicate)
                {
                    continue;
                }
                if dep.kind == DepKind::Dev {
                    if member {
                        dev.push(dep.name.as_str());
                    }
                } else {
                    normal.push(dep.name.as_str());
                }
            }
            (normal, dev)
        }
        None => (
            package
                .dependencies
                .iter()
                .map(|d| d.name.as_str())
                .collect(),
            Vec::new(),
        ),
    }
}

/// Dependency edges from the lockfile's resolved graph: a manifest's normal
/// dependencies gate all its units; dev-dependencies gate only test and
/// bench units; a package with no manifest treats every resolved dependency
/// as normal. W40: an optional dependency gates only when the feature
/// resolution activated it, and a registry package's dev-dependencies never
/// gate (cargo never resolves them for a library build). Computed
/// read-only, then assigned, so the index lookups never alias a mutable
/// unit.
fn build_edges(
    lock: &Lockfile,
    workspace: &Workspace<'_>,
    resolved: &ResolvedFeatures,
    units: &[Unit],
) -> Result<Vec<Vec<usize>>, Error> {
    let mut all_deps: Vec<Vec<usize>> = Vec::with_capacity(units.len());
    for unit in units {
        let lock_index = lock
            .packages
            .iter()
            .position(|p| p.name == unit.package && p.version == unit.version)
            .ok_or_else(|| Error::Ingest(format!("unit {} has no lockfile entry", unit.package)))?;
        let package = &lock.packages[lock_index];
        let manifest = workspace
            .manifest_of
            .get(&(package.name.clone(), package.version.clone()))
            .copied();
        let member = !package
            .source
            .as_deref()
            .is_some_and(|source| source.starts_with("registry"));
        let (normal, dev) = gate_names_of(manifest, member, package);
        let resolved_deps = package
            .dependencies
            .iter()
            .map(|dep| resolve_lock(lock, dep))
            .collect::<Result<Vec<_>, _>>()?;
        let mut dep_indices = Vec::new();
        for dep_index in resolved_deps {
            let dep = &lock.packages[dep_index];
            let requested_normal = normal.contains(&dep.name.as_str()) || manifest.is_none();
            let requested_dev = dev.contains(&dep.name.as_str());
            // W40: an optional dependency the resolution never activated
            // gates no edge — the unit neither compiles it nor binds it.
            if let Some(manifest) = manifest
                && let Some(spec) = manifest
                    .dependencies
                    .iter()
                    .find(|spec| spec.name == dep.name && spec.optional)
                && !resolved
                    .activated
                    .get(&(unit.package.clone(), unit.version.clone()))
                    .is_some_and(|set| set.contains(&spec.declared_name))
            {
                continue;
            }
            let gates = match unit.kind {
                TargetKind::Lib | TargetKind::Bin => requested_normal,
                TargetKind::Test | TargetKind::Bench => requested_normal || requested_dev,
            };
            if !gates {
                continue;
            }
            let dep_lib_name = workspace.lib_name_of(&(dep.name.clone(), dep.version.clone()));
            // W41: a closure can carry two versions of one package — the
            // edge binds the resolved row's version, never the first unit
            // that answers to the name.
            let index = units
                .iter()
                .position(|u| {
                    u.package == dep.name
                        && u.version == dep.version
                        && u.profile == unit.profile
                        && u.kind == TargetKind::Lib
                        && u.name == dep_lib_name
                })
                .ok_or_else(|| {
                    Error::Ingest(format!(
                        "dependency {} has no lib unit for profile {}",
                        dep.name,
                        unit.profile.label()
                    ))
                })?;
            dep_indices.push(index);
        }
        // W37: a package's bin gates on its own package's lib — cargo
        // links every bin against its package's lib automatically, so the
        // edge is part of the resolved graph even when no manifest byte
        // names it. A package with no lib unit (bin-only) has no edge to
        // fold.
        if unit.kind == TargetKind::Bin {
            let lib_name = workspace.lib_name_of(&(unit.package.clone(), unit.version.clone()));
            let own_lib = units.iter().position(|candidate| {
                candidate.package == unit.package
                    && candidate.version == unit.version
                    && candidate.profile == unit.profile
                    && candidate.kind == TargetKind::Lib
                    && candidate.name == lib_name
            });
            match own_lib {
                Some(index) if !dep_indices.contains(&index) => dep_indices.push(index),
                _ => {}
            }
        }
        all_deps.push(dep_indices);
    }
    Ok(all_deps)
}

impl Graph {
    /// §1.4 `smelt build` step 2: ingest the resolved lockfile and the
    /// workspace manifests (by content) into the unit DAG — one [`Unit`] per
    /// `package × profile × target`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ingest`] when a manifest's package or a declared
    /// dependency is not in the lockfile (the lock is the resolved graph —
    /// nothing is guessed), when an ambiguous same-name lock entry cannot be
    /// pinned to a version, or when the dependency graph is cyclic.
    pub fn ingest(lock: &Lockfile, manifests: &[Manifest]) -> Result<Self, Error> {
        let workspace = Workspace::collect(lock, manifests)?;
        let resolved = resolve_features(lock, &workspace)?;
        let mut units = build_units(lock, manifests, &workspace, &resolved)?;

        // Deterministic order: package, profile, kind, target name.
        units.sort_by(|a, b| {
            (&a.package, a.profile, a.kind, &a.name).cmp(&(&b.package, b.profile, b.kind, &b.name))
        });
        let edges = build_edges(lock, &workspace, &resolved, &units)?;
        for (unit, deps) in units.iter_mut().zip(edges) {
            unit.deps = deps;
        }

        // Workspace member unit indices, after sorting. W40: a manifest the
        // join carries for a REGISTRY-sourced package (the closure's own
        // `[features]` facts) is not a workspace root — cargo's members are
        // the checkout's packages, and a registry package's units join the
        // schedule only through the dependency edges its consumers gate, so
        // a build-dependency closure's crates are never scheduling roots of
        // their own.
        let workspace_units: Vec<usize> = units
            .iter()
            .enumerate()
            .filter(|(_, unit)| {
                let carried = workspace
                    .manifest_of
                    .contains_key(&(unit.package.clone(), unit.version.clone()));
                carried
                    && !lock
                        .packages
                        .iter()
                        .find(|row| row.name == unit.package)
                        .and_then(|row| row.source.as_deref())
                        .is_some_and(|source| source.starts_with("registry"))
            })
            .map(|(i, _)| i)
            .collect();

        let mut graph = Self {
            units,
            workspace: Vec::new(),
        };
        graph.compute_keys()?;
        graph.workspace = workspace_units;
        Ok(graph)
    }

    /// Compute every unit's key post-order over its dependency keys.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ingest`] when the dependency graph is cyclic.
    fn compute_keys(&mut self) -> Result<(), Error> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Mark {
            None,
            Active,
            Done,
        }
        let mut marks = vec![Mark::None; self.units.len()];
        let mut order: Vec<usize> = Vec::with_capacity(self.units.len());
        for root in 0..self.units.len() {
            let mut stack: Vec<usize> = vec![root];
            while let Some(unit) = stack.pop() {
                match marks[unit] {
                    Mark::Done => {}
                    Mark::Active => {
                        marks[unit] = Mark::Done;
                        order.push(unit);
                    }
                    Mark::None => {
                        marks[unit] = Mark::Active;
                        stack.push(unit);
                        for &dep in self.units[unit].deps.iter().rev() {
                            match marks[dep] {
                                Mark::Active => {
                                    return Err(Error::Ingest(format!(
                                        "unit graph is cyclic at {}",
                                        self.units[dep].package
                                    )));
                                }
                                Mark::None => stack.push(dep),
                                Mark::Done => {}
                            }
                        }
                    }
                }
            }
        }
        for unit in order {
            let package = self.units[unit].package.clone();
            let version = self.units[unit].version.clone();
            let name = self.units[unit].name.clone();
            let profile = self.units[unit].profile;
            let kind = self.units[unit].kind;
            let edition = self.units[unit].edition;
            let features = features_part(&self.units[unit].features);
            let dep_keys = self.units[unit]
                .deps
                .iter()
                .flat_map(|dep| self.units[*dep].key.as_bytes().as_slice())
                .copied()
                .collect::<Vec<u8>>();
            let key = Key::domain(
                UNIT_KEY_LABEL,
                &[
                    package.as_bytes(),
                    version.as_bytes(),
                    &[profile.code()],
                    &[kind.code()],
                    name.as_bytes(),
                    &[edition.code()],
                    features.as_bytes(),
                    &dep_keys,
                ],
            );
            self.units[unit].key = key;
        }
        Ok(())
    }

    /// The units in deterministic (package, profile, kind, name) order.
    #[must_use]
    pub fn units(&self) -> &[Unit] {
        &self.units
    }

    /// Mutable unit access, for the driver's post-ingest facts: a
    /// registry-resolved unit's true edition comes from the manifest the
    /// cache tree declares (W36) — the graph ingested the cargo 2015
    /// default because no workspace byte names it. Keys stay as computed:
    /// the read-list's `Flags` group covers the compile-time edition.
    pub fn units_mut(&mut self) -> &mut [Unit] {
        &mut self.units
    }

    /// Unit count.
    #[must_use]
    pub fn len(&self) -> usize {
        self.units.len()
    }

    /// Whether the graph has no units.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// The units of the workspace members the manifests declare, in unit
    /// order. These are the graph's answerable roots: a generation
    /// certificate records this workspace shape.
    #[must_use]
    pub fn workspace_units(&self) -> &[usize] {
        &self.workspace
    }

    /// The §2.3.6 scheduler adjacency: for each unit, the dependency unit
    /// indices its FE gates on. Feed it to
    /// [`drive_sched`](crate::drive_sched) to overlap codegen with the
    /// front-ends the ingested graph requires.
    #[must_use]
    pub fn sched_adjacency(&self) -> Vec<Vec<usize>> {
        self.units.iter().map(|unit| unit.deps.clone()).collect()
    }

    /// Encodes the graph for a CAS record: length-prefixed fields per unit,
    /// the workspace flag, keys and dependency indices verbatim. Decoding
    /// with [`Graph::decode`] reproduces the same units, keys, adjacency,
    /// and workspace membership.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when a count or dependency index does not
    /// fit the `u32` field that stores it. The record decodes into a wrong
    /// graph if a field is clamped, and the crate's contract is "never a
    /// silent byte" — so an oversized graph is an error, not a truncated
    /// encoding.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        push_u32(
            &mut out,
            u32::try_from(self.units.len()).map_err(|_| Error::Overflow)?,
        );
        for (i, unit) in self.units.iter().enumerate() {
            push_str(&mut out, &unit.package);
            push_str(&mut out, &unit.version);
            push_str(&mut out, &unit.name);
            out.push(unit.profile.code());
            out.push(unit.kind.code());
            out.push(unit.edition.code());
            push_u32(
                &mut out,
                u32::try_from(unit.features.len()).map_err(|_| Error::Overflow)?,
            );
            for feature in &unit.features {
                push_str(&mut out, feature);
            }
            out.extend_from_slice(unit.key.as_bytes());
            push_u32(
                &mut out,
                u32::try_from(unit.deps.len()).map_err(|_| Error::Overflow)?,
            );
            for dep in &unit.deps {
                let dep = u32::try_from(*dep).map_err(|_| Error::Overflow)?;
                push_u32(&mut out, dep);
            }
            out.push(u8::from(self.workspace.contains(&i)));
        }
        Ok(out)
    }

    /// Decodes a graph encoded with [`Graph::encode`]. Keys are read
    /// verbatim — the encoder is the only writer, and its inputs are
    /// content keys already.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the bytes end mid-record,
    /// [`Error::Integrity`] when a decoded profile, target kind, or
    /// dependency index is out of range.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut cursor = Reader { bytes, at: 0 };
        let count = cursor.u32()? as usize;
        let mut units = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            let package = cursor.string()?;
            let version = cursor.string()?;
            let name = cursor.string()?;
            let profile = Profile::from_code(cursor.u8()?).ok_or(Error::Integrity)?;
            let kind = TargetKind::from_code(cursor.u8()?).ok_or(Error::Integrity)?;
            let edition = Edition::from_code(cursor.u8()?).ok_or(Error::Integrity)?;
            let feature_count = cursor.u32()? as usize;
            let mut features = BTreeSet::new();
            for _ in 0..feature_count {
                features.insert(cursor.string()?);
            }
            let key_bytes = cursor.bytes(32)?;
            let mut key = [0_u8; 32];
            key.copy_from_slice(key_bytes);
            let dep_count = cursor.u32()? as usize;
            let mut deps = Vec::with_capacity(dep_count.min(4096));
            for _ in 0..dep_count {
                let dep = cursor.u32()? as usize;
                deps.push(dep);
            }
            let in_workspace = cursor.u8()?;
            units.push((
                Unit {
                    package,
                    version,
                    profile,
                    kind,
                    name,
                    edition,
                    features,
                    key: Key::from_bytes(key),
                    deps,
                },
                in_workspace == 1,
            ));
        }
        for (unit, _) in &units {
            if unit.deps.iter().any(|dep| *dep >= units.len()) {
                return Err(Error::Integrity);
            }
        }
        let workspace = units
            .iter()
            .enumerate()
            .filter(|(_, (_, in_workspace))| *in_workspace)
            .map(|(i, _)| i)
            .collect();
        let units = units.into_iter().map(|(unit, _)| unit).collect();
        Ok(Self { units, workspace })
    }
}

/// Length-prefix push helpers shared by the encoder.
fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_str(out: &mut Vec<u8>, value: &str) {
    push_u32(out, u32::try_from(value.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(value.as_bytes());
}

/// A bounds-checked little-endian reader for [`Graph::decode`].
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8], Error> {
        let end = self.at.checked_add(len).ok_or(Error::Overflow)?;
        if end > self.bytes.len() {
            return Err(Error::Truncated);
        }
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, Error> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn string(&mut self) -> Result<String, Error> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| Error::Integrity)
    }

    fn bytes(&mut self, len: usize) -> Result<&[u8], Error> {
        self.take(len)
    }
}
