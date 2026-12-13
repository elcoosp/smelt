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
//! * **Feature folding is first-order**: a package's effective feature set is
//!   the union of the features every workspace manifest requests for it,
//!   plus `"default"` when any requester leaves default features on. A
//!   member with no requesters builds with its defaults (cargo's workspace
//!   default). Feature requests of the `name/feature` form fold onto
//!   `name`; the features external packages request of each other are not
//!   recorded in `Cargo.lock`, so they are out of reach without running
//!   cargo — the documented boundary of the "by CONTENT" rule.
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
/// path it overrides (W35), and the proc-macro flag (W36's boundary
/// classification reads it).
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
}

/// One dependency declaration a manifest makes, with the feature request it
/// carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepSpec {
    /// The dependency's real package name (after a `package = "…"` rename).
    pub name: String,
    /// The version requirement, when the declaration records one.
    pub version_request: Option<String>,
    /// Features the declaration requests (plain and `name/feature` forms).
    pub features: BTreeSet<String>,
    /// Whether the declaration leaves default features enabled. Cargo's
    /// default is `true`.
    pub default_features: bool,
    /// Which section declared this dependency.
    pub kind: DepKind,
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

fn parse_dependency_value(name: &str, value: &toml::Value, kind: DepKind) -> DepSpec {
    let mut spec = DepSpec {
        name: name.to_string(),
        version_request: None,
        features: BTreeSet::new(),
        default_features: true,
        kind,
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
        }
        _ => {}
    }
    spec
}

fn parse_features_of(
    name: &str,
    features: &BTreeSet<String>,
    requests: &mut BTreeMap<String, FeatureRequests>,
) {
    for feature in features {
        if let Some((other, feature)) = feature.split_once('/') {
            // `name/feature` cross-package syntax: the feature folds onto
            // `name`; `dep:` markers and intra-package aliases are declared
            // in `[features]`, not requested by dependents.
            requests
                .entry(other.to_string())
                .or_default()
                .features
                .insert(feature.to_string());
        } else {
            requests
                .entry(name.to_string())
                .or_default()
                .features
                .insert(feature.clone());
        }
    }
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

        let mut targets = Vec::new();
        if let Some(lib) = root.get("lib").and_then(toml::Value::as_table) {
            let (name, path) = target_decl(lib, "lib", &package)?;
            targets.push(TargetSpec {
                kind: TargetKind::Lib,
                proc_macro: lib
                    .get("proc-macro")
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false),
                name,
                path,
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
                    let (name, path) = target_decl(table, field, &package)?;
                    targets.push(TargetSpec {
                        kind,
                        proc_macro: false,
                        name,
                        path,
                    });
                }
            }
        }
        if targets.is_empty() {
            // No target section at all: cargo's implicit default lib.
            targets.push(TargetSpec {
                kind: TargetKind::Lib,
                proc_macro: false,
                name: package.clone(),
                path: None,
            });
        }

        let mut dependencies = Vec::new();
        for (section, kind) in [
            ("dependencies", DepKind::Normal),
            ("dev-dependencies", DepKind::Dev),
        ] {
            if let Some(deps) = root.get(section).and_then(toml::Value::as_table) {
                for (name, value) in deps {
                    dependencies.push(parse_dependency_value(name, value, kind));
                }
            }
        }

        let mut declared_features = BTreeSet::new();
        if let Some(features) = root.get("features").and_then(toml::Value::as_table) {
            for name in features.keys() {
                declared_features.insert(name.clone());
            }
        }

        Ok(Self {
            package,
            version,
            edition,
            targets,
            dependencies,
            declared_features,
        })
    }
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

/// Manifest facts the ingestion collects before any unit exists: the feature
/// requests every workspace manifest makes, the `[lib]` names that replace
/// default-named lib units, the declared editions, and the manifests indexed
/// by package name.
struct Workspace<'a> {
    requests: BTreeMap<String, FeatureRequests>,
    lib_names: BTreeMap<String, String>,
    editions: BTreeMap<String, Edition>,
    manifest_of: BTreeMap<&'a str, &'a Manifest>,
}

impl<'a> Workspace<'a> {
    /// Collects the workspace facts from the manifests. Two manifests
    /// declaring the same package are an error — the unit axis would be
    /// ambiguous.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ingest`] when two manifests declare one package.
    fn collect(manifests: &'a [Manifest]) -> Result<Self, Error> {
        let mut requests: BTreeMap<String, FeatureRequests> = BTreeMap::new();
        let mut lib_names: BTreeMap<String, String> = BTreeMap::new();
        let mut editions: BTreeMap<String, Edition> = BTreeMap::new();
        let mut manifest_of: BTreeMap<&str, &Manifest> = BTreeMap::new();
        for manifest in manifests {
            if manifest_of
                .insert(manifest.package.as_str(), manifest)
                .is_some()
            {
                return Err(Error::Ingest(format!(
                    "two manifests declare package {}",
                    manifest.package
                )));
            }
            editions.insert(manifest.package.clone(), manifest.edition);
            for spec in &manifest.targets {
                if spec.kind == TargetKind::Lib {
                    lib_names.insert(manifest.package.clone(), spec.name.clone());
                }
            }
            for dep in &manifest.dependencies {
                let entry = requests.entry(dep.name.clone()).or_default();
                entry.requested = true;
                entry.default_on |= dep.default_features;
                parse_features_of(&dep.name, &dep.features, &mut requests);
            }
        }
        Ok(Self {
            requests,
            lib_names,
            editions,
            manifest_of,
        })
    }

    /// A package's effective feature set: every request, plus `default` when
    /// any requester left defaults on — or when nothing requested it (the
    /// workspace's own default-feature resolution).
    fn features_of(&self, name: &str) -> BTreeSet<String> {
        match self.requests.get(name) {
            Some(entry) if entry.requested => {
                let mut features = entry.features.clone();
                if entry.default_on {
                    features.insert("default".to_string());
                }
                features
            }
            _ => BTreeSet::from(["default".to_string()]),
        }
    }

    /// The lib unit name `package` builds under: the manifest's `[lib]`
    /// name when one is declared, else the package name.
    fn lib_name_of(&self, package: &str) -> String {
        self.lib_names
            .get(package)
            .cloned()
            .unwrap_or_else(|| package.to_string())
    }

    /// The edition `package`'s units compile under: the manifest's declared
    /// value, or cargo's 2015 default for a package the workspace carries
    /// no manifest of (a resolved external crate — its manifest is not a
    /// workspace byte, so the default is what the content rule can know;
    /// the driver folds the resolved manifest's true edition into the
    /// compile argv and the record's `Flags` read at build time).
    fn edition_of(&self, package: &str) -> Edition {
        self.editions
            .get(package)
            .copied()
            .unwrap_or(Edition::E2015)
    }
}

/// Resolves a dependency name (and optional exact pin) to the lock package
/// index; ambiguity without a pin is an error.
///
/// # Errors
///
/// Returns [`Error::Ingest`] when the name is not in the lockfile (the
/// resolved graph — nothing is guessed) or is ambiguous without a pin.
fn resolve_lock(lock: &Lockfile, dep: &LockDependency) -> Result<usize, Error> {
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
                Error::Ingest(format!(
                    "lockfile resolves {} more than once and no pin selects one",
                    dep.name
                ))
            })
        }
    }
}

/// Every resolved package gets a lib unit per profile; manifest targets add
/// bin/test/bench units, and every declared dependency is validated against
/// the lockfile — an unresolved name is an error, never a guessed node.
fn build_units(
    lock: &Lockfile,
    manifests: &[Manifest],
    workspace: &Workspace<'_>,
) -> Result<Vec<Unit>, Error> {
    let mut units: Vec<Unit> = Vec::new();
    for package in &lock.packages {
        let features = workspace.features_of(&package.name);
        let lib_name = workspace.lib_name_of(&package.name);
        let edition = workspace.edition_of(&package.name);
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
        // manifest's own version.
        resolve_lock(
            lock,
            &LockDependency {
                name: manifest.package.clone(),
                version: None,
            },
        )?;
        // Every declared dependency must resolve too: the lockfile is the
        // resolved graph, so a manifest dependency it does not name is an
        // inconsistent workspace — an error, never a guessed node.
        for dep in &manifest.dependencies {
            resolve_lock(
                lock,
                &LockDependency {
                    name: dep.name.clone(),
                    version: None,
                },
            )?;
        }
        for spec in &manifest.targets {
            if spec.kind == TargetKind::Lib {
                // The manifest's lib replaced the lock's lib unit above.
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
                    features: workspace.features_of(&manifest.package),
                    key: Key::from_bytes([0; 32]),
                    deps: Vec::new(),
                });
            }
        }
    }
    Ok(units)
}

/// Dependency edges from the lockfile's resolved graph: a manifest's normal
/// dependencies gate all its units; dev-dependencies gate only test and
/// bench units; a package with no manifest treats every resolved dependency
/// as normal. Computed read-only, then assigned, so the index lookups never
/// alias a mutable unit.
fn build_edges(
    lock: &Lockfile,
    workspace: &Workspace<'_>,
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
        let manifest = workspace.manifest_of.get(package.name.as_str()).copied();
        let (normal, dev): (Vec<&str>, Vec<&str>) = match manifest {
            Some(manifest) => {
                let mut normal = Vec::new();
                let mut dev = Vec::new();
                for dep in &manifest.dependencies {
                    if dep.kind == DepKind::Dev {
                        dev.push(dep.name.as_str());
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
        };
        let resolved = package
            .dependencies
            .iter()
            .map(|dep| resolve_lock(lock, dep))
            .collect::<Result<Vec<_>, _>>()?;
        let mut dep_indices = Vec::new();
        for lock_index in resolved {
            let dep = &lock.packages[lock_index];
            let requested_normal = normal.contains(&dep.name.as_str()) || manifest.is_none();
            let requested_dev = dev.contains(&dep.name.as_str());
            let gates = match unit.kind {
                TargetKind::Lib | TargetKind::Bin => requested_normal,
                TargetKind::Test | TargetKind::Bench => requested_normal || requested_dev,
            };
            if !gates {
                continue;
            }
            let dep_lib_name = workspace.lib_name_of(&dep.name);
            let index = units
                .iter()
                .position(|u| {
                    u.package == dep.name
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
            let lib_name = workspace.lib_name_of(&unit.package);
            let own_lib = units.iter().position(|candidate| {
                candidate.package == unit.package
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
        let workspace = Workspace::collect(manifests)?;
        let mut units = build_units(lock, manifests, &workspace)?;

        // Deterministic order: package, profile, kind, target name.
        units.sort_by(|a, b| {
            (&a.package, a.profile, a.kind, &a.name).cmp(&(&b.package, b.profile, b.kind, &b.name))
        });
        let edges = build_edges(lock, &workspace, &units)?;
        for (unit, deps) in units.iter_mut().zip(edges) {
            unit.deps = deps;
        }

        // Workspace member unit indices, after sorting.
        let workspace_units: Vec<usize> = units
            .iter()
            .enumerate()
            .filter(|(_, unit)| {
                workspace
                    .manifest_of
                    .get(unit.package.as_str())
                    .is_some_and(|manifest| manifest.version == unit.version)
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
