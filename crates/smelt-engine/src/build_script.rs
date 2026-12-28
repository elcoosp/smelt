//! The §3.2 build-script execution half: the real I/O edge the plan defers
//! to the driver.
//!
//! §3.2 "`build.rs` scripts" of `docs/ARCHITECTURE.md` (the W32 acceptance
//! line):
//!
//! > "Run sandboxed; the files/env they declare (`cargo:rerun-if-changed`,
//! >  `cargo:rerun-if-env-changed`) are keyed. Outputs cached by content.
//! >  The script's `OUT_DIR` contents join the key of the crate that reads
//! >  them."
//!
//! and §3.2's delegation:
//!
//! > "The sandboxed execution of the script is the driver's job."
//!
//! The sans-IO keying core already lived in `smelt_cas::drive_rerun`; this
//! module wraps it with the real nouns §3.2 names:
//!
//! * the `build.rs` is compiled to a host binary through a real worker
//!   (`Pool::send` of a `--crate-type bin` job — stock rustc, the same
//!   `compiler_entrypoint` loop every lib unit rides);
//! * that binary is SPAWNED as a real sandboxed process (a restricted env —
//!   `OUT_DIR`, `CARGO_MANIFEST_DIR`, and the cargo package facts only —
//!   and a captured stdout);
//! * the `cargo:rerun-if-changed`/`cargo:rerun-if-env-changed` directives
//!   its stdout carries are parsed and folded into the run's declared
//!   [`ReadList`], which [`smelt_cas::drive_rerun`] diffs against the prior
//!   run's to decide rerun-or-reuse;
//! * the `OUT_DIR` contents land in the CAS under their content keys, and
//!   their digest joins the reading crate's key through
//!   [`smelt_cas::join_out_dir`];
//! * a reuse (declarations unchanged) serves the cached `OUT_DIR` from the
//!   CAS without re-spawning the script — the no-op path the warm-edit row
//!   pins.
//!
//! The reader's compile reaches the generated file through the same CAS
//! VFS every source rides: the `OUT_DIR` env is the canonical VFS path the
//! generated file is registered at, so `env!("OUT_DIR")` and
//! `include!(concat!(env!("OUT_DIR"), …))` resolve through the arena, not
//! the disk. INV-07: every noun here is a real external interface — a
//! spawned worker, a spawned build-script process — never a simulation.
//!
//! ## The registry half (§3.2, the handoff's "Not-run" item)
//!
//! The build-dependency slice the W33 completion note landed compiles
//! *vendored path deps* — a version-only request (a registry build dep) was
//! refused honestly because its source is not in the checkout. The
//! machine-readable handoff (`docs/STATUS.md`, "Not-run (honest, §0
//! environment honesty)") names that refusal the slice's remaining gap:
//!
//! > "Registry build dependencies (non-path) — the §3.2 build-dep slice
//! >  compiles vendored path deps; a registry build dep refuses honestly
//! >  (its source is not in the checkout)."
//!
//! This half closes it with the established placement (§0: wrap the
//! existing core, add the real I/O edge): the resolution *decision* is the
//! sans-IO [`decide_registry_source`] — the lock's pinned registry row
//! (`smelt_cas::Lockfile`, §2.1's "Parse `Cargo.lock` … by content")
//! against the extracted trees the *local* cargo registry cache carries —
//! and the real edges read the lock, list the cache, and compile the
//! resolved trees to host rlibs through real workers (the same
//! `compile_build_dep` path the vendored slice rides). The honesty
//! boundary moves with the facts: a dep the lock pins but the cache does
//! not carry is refused, never guessed from a neighboring version — the
//! planted control is the wrong-version detector (§3.7). The registry
//! source's trust root stays local-only (zero network, the §4.3 posture):
//! cargo already extracted and checksummed the tree at fetch time, and the
//! driver keys the bytes it reads (INV-01: a value is valid by its key or
//! its read-list).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use smelt_cas::{
    FileStore, Group, Key, LockPackage, Lockfile, MappedStore, Profile, ReadList, RerunOp,
    RerunReport, Store, Tag, drive_rerun, join_out_dir,
};

use crate::pool::{DriverError, Pool, io_error};
use crate::proto::{Job, Outcome, Report};

/// The domain label the per-package build-script prior record is stored
/// under, so the record can never alias a blob, read-list, or unit key
/// hashed from the same bytes.
const PRIOR_LABEL: &str = "smelt buildscript prior 1";

/// The domain label the `OUT_DIR` digest is hashed under, so a reader key
/// built here can never alias a unit key or a rerun key from the same bytes
/// (mirrors `smelt_cas::rerun`'s `READER_LABEL`).
const OUT_DIR_LABEL: &str = "smelt outdir 1";

/// The poll tick the build-script compile waits on (mirrors the scheduler's
/// `POLL_TICK`): short enough that a one-off compile answers promptly, long
/// enough that the read thread does not spin.
const POLL_TICK: Duration = Duration::from_millis(2);

/// One build script the graph ingestion recognized: the package, its
/// `build.rs` content key, the canonical VFS name the worker compiles it
/// under, and the reader lib unit whose key the `OUT_DIR` digest joins.
///
/// Recognition is graph ingestion (§0 placement: the driver's
/// `ingest_fixture` path): a package whose checkout carries a `build.rs`
/// yields a plan keyed by its reader lib unit's graph index. The unit DAG
/// itself stays lib-only (slice 1); the build script is a per-reader pre-FE
/// step this module owns.
#[derive(Clone, Debug)]
pub struct BuildScriptPlan {
    /// The package the build script belongs to.
    pub package: String,
    /// The `build.rs` content key: who ran.
    pub script_key: Key,
    /// The canonical VFS name the worker compiles the script under
    /// (`<package>/build.rs`), so the compile's path surface is
    /// checkout-free, identical in every checkout.
    pub script_name: PathBuf,
    /// The reader lib unit's graph index whose key the `OUT_DIR` digest
    /// joins.
    pub reader: usize,
    /// W49: the directory the script's tree lives in — the checkout's
    /// member dir or the registry cache's extracted tree. The spawn's
    /// `CARGO_MANIFEST_DIR` and the rerun-if-changed resolution read it;
    /// a registry-sourced script's tree is not the fixture-shaped
    /// `root/<package>` a corpus carries.
    pub dir: PathBuf,
    /// W49: the script's whole include surface — every file in the script's
    /// tree, at the canonical VFS path (`<package>/<relative>`), keyed by
    /// content. `include!`/`#[path]` in a `build.rs` resolve siblings
    /// (`crossbeam-utils`' `include!("no_atomic.rs")`), so the script
    /// compile's job serves the tree, not the script alone.
    pub sources: BTreeMap<PathBuf, Key>,
}

/// The stored prior run for one package's build script (§3.2 "Outputs
/// cached by content"): the script key, the declarations the last run
/// recorded (each `cargo:rerun-if-changed` path and `cargo:rerun-if-env-
/// changed` name with the content/value digest it hashed), the `OUT_DIR`
/// digest it produced, and the manifest of `OUT_DIR` files (name → content
/// key) a reuse serves straight from the CAS without re-spawning. The
/// declarations carry paths/names so the next build re-hashes them against
/// the current checkout — the read-list stores digests alone, which cannot
/// re-resolve.
#[derive(Clone, Debug)]
pub struct BuildScriptPrior {
    /// The script content key the last run compiled.
    pub script: Key,
    /// The `cargo:rerun-if-changed` paths the last run declared, with the
    /// content digest each hashed, in declaration order.
    pub declared_files: Vec<(String, Key)>,
    /// The `cargo:rerun-if-env-changed` names the last run declared, with
    /// the value digest each hashed, in declaration order.
    pub declared_envs: Vec<(String, Key)>,
    /// The `OUT_DIR` digest the last run produced.
    pub out_dir: Key,
    /// The `OUT_DIR` files the last run wrote, canonical name → content key,
    /// sorted by name so the digest is stable.
    pub files: Vec<(String, Key)>,
    /// W49: the `cargo:rustc-cfg` names the last run emitted, in
    /// declaration order — the reader compiles with `--cfg` for each, and a
    /// reuse serves the same names without a spawn (the script key leads
    /// the read-list, so a changed script reruns and re-derives).
    pub cfgs: Vec<String>,
    /// W49: the `cargo:rustc-env` constants the last run emitted — the
    /// reader's `env!()` reads them, so a reuse serves the raw values.
    pub envs: Vec<(String, String)>,
}

impl BuildScriptPrior {
    /// The declared read-list `drive_rerun` diffs against: the script's own
    /// key under `Source`, every declared file's content under `Source`, and
    /// every declared env value's digest under `Env`.
    fn declared_readlist(&self) -> ReadList {
        let mut list = ReadList::new();
        list.push(Group::Source, self.script);
        for (_, key) in &self.declared_files {
            list.push(Group::Source, *key);
        }
        for (_, key) in &self.declared_envs {
            list.push(Group::Env, *key);
        }
        list
    }

    /// Encode the prior record for the records store: the script key, the
    /// `OUT_DIR` digest, the declared file and env lists (each name + digest),
    /// and the `OUT_DIR` file manifest.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(self.script.as_bytes());
        out.extend_from_slice(self.out_dir.as_bytes());
        encode_named_keys(&mut out, &self.declared_files);
        encode_named_keys(&mut out, &self.declared_envs);
        encode_named_keys(&mut out, &self.files);
        encode_str_list(&mut out, &self.cfgs);
        encode_str_pairs(&mut out, &self.envs);
        out
    }

    /// Decode a prior record.
    ///
    /// # Errors
    ///
    /// Returns a string when the body is short or a name is not UTF-8.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = 0;
        let script = take_key(bytes, &mut cursor)?;
        let out_dir = take_key(bytes, &mut cursor)?;
        let declared_files = decode_named_keys(bytes, &mut cursor)?;
        let declared_envs = decode_named_keys(bytes, &mut cursor)?;
        let files = decode_named_keys(bytes, &mut cursor)?;
        let cfgs = decode_str_list(bytes, &mut cursor)?;
        let envs = decode_str_pairs(bytes, &mut cursor)?;
        Ok(Self {
            script,
            declared_files,
            declared_envs,
            out_dir,
            files,
            cfgs,
            envs,
        })
    }
}

/// Encode a `Vec<(name, key)>`: a count, then each name (length-prefixed)
/// and its 32-byte key.
fn encode_named_keys(out: &mut Vec<u8>, entries: &[(String, Key)]) {
    out.extend_from_slice(
        &u32::try_from(entries.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    for (name, key) in entries {
        out.extend_from_slice(&u32::try_from(name.len()).unwrap_or(u32::MAX).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(key.as_bytes());
    }
}

/// Decode a `Vec<(name, key)>`.
fn decode_named_keys(bytes: &[u8], cursor: &mut usize) -> Result<Vec<(String, Key)>, String> {
    let count = take_u32(bytes, cursor)? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let name_len = take_u32(bytes, cursor)? as usize;
        let name = String::from_utf8(take_raw(bytes, cursor, name_len)?.to_vec())
            .map_err(|_| "a name was not UTF-8".to_owned())?;
        let key = take_key(bytes, cursor)?;
        out.push((name, key));
    }
    Ok(out)
}

/// One build script's answer in a [`smelt_driver::BuildReport`]: whether the
/// script ran this build, the `OUT_DIR` digest, the reader unit's graph key,
/// and the reader key the join produced.
#[derive(Clone, Debug)]
pub struct BuildScriptOutcome {
    /// The package the build script belongs to.
    pub package: String,
    /// Whether the script was spawned this build (`drive_rerun` rerun, or no
    /// prior record). `false` on a reuse — the cached `OUT_DIR` served from
    /// the CAS.
    pub ran: bool,
    /// `drive_rerun`'s rerun decision for the run.
    pub rerun: bool,
    /// The reader lib unit's graph content key — the identity the `OUT_DIR`
    /// digest joins into (§3.2).
    pub unit_key: Key,
    /// The `OUT_DIR` digest the run produced (or reused).
    pub out_dir_key: Key,
    /// The reader lib unit's key with the `OUT_DIR` digest joined in
    /// (§3.2), or the unjoined key when the INV-01 plant drops the join.
    pub reader_key: Key,
}

/// The full harvest of one build-script execution: the report-row outcome,
/// the reader's extra sources (the `OUT_DIR` files at their canonical VFS
/// paths), the reader's per-job env (`OUT_DIR`), and the prior record to
/// store for the next build.
#[derive(Clone, Debug)]
pub(crate) struct BuildScriptRun {
    pub outcome: BuildScriptOutcome,
    pub reader_sources: Vec<(PathBuf, Key)>,
    pub reader_env: BTreeMap<String, String>,
    /// W49: the `cargo:rustc-cfg` names the reader compiles with — a fresh
    /// run's parsed directives, or the prior record's on a reuse.
    pub reader_cfgs: Vec<String>,
    pub prior: BuildScriptPrior,
}

/// The fixed-address key the prior build-script record for `package` lives
/// under in the records store, so the next build re-opens it without a scan.
#[must_use]
pub fn build_script_prior_key(package: &str) -> Key {
    Key::domain(PRIOR_LABEL, &[package.as_bytes()])
}

/// The canonical VFS name a package's `build.rs` compiles under.
#[must_use]
pub fn script_name_of(package: &str) -> PathBuf {
    Path::new(package).join("build.rs")
}

/// The canonical `OUT_DIR` path the reader's compile sees: an absolute path
/// under the build dir, stable across builds, so the reader's read-list keys
/// on the `OUT_DIR` file *content*, never the path spelling.
#[must_use]
fn reader_out_dir(smelt_dir: &Path, package: &str) -> PathBuf {
    smelt_dir.join("build-out").join(package)
}

/// One build dependency a package's `[build-dependencies]` declares — a
/// path dependency out of the checkout, or a registry dependency resolved
/// from the local cargo registry cache (the §3.2 slice plus its registry
/// half: the vendored-fixture shape and the version-only shape both end at
/// a real source dir a worker compiles).
#[derive(Clone, Debug)]
pub struct BuildDepPlan {
    /// The crate name the `--extern` binds the compiled rlib under.
    pub name: String,
    /// The absolute source dir the manifest's `path` resolved to.
    pub source: PathBuf,
    /// The `[package].edition` the dep's manifest declares (`2015` default).
    pub edition: String,
    /// The names of the deps this dep's own `[dependencies]` declare
    /// (compiled first, so the `--extern` list is dependency-first; path
    /// deps resolve out of the checkout, registry deps through the
    /// registry half).
    pub deps: Vec<String>,
}

/// One registry dependency a manifest's dependency table declares: the
/// package name and the `version` request it carries (`None` when the
/// entry names no version).
pub(crate) type RegistryRequest = (String, Option<String>);

/// Parse one manifest's `[package]` name/edition and the path-dep and
/// registry-dep requests of one dependency table. Returns `(name, edition,
/// path-dep names, registry-dep requests)`. The split is the declared
/// `path` key: an entry with one is a checkout dep, an entry without one is
/// a version request (a registry dep the lock pins — or, honestly refused
/// at resolution, a git/patched dep the registry half cannot serve). The
/// registry requests carry the manifest's `version` string when it declares
/// one — the exact pin the resolution matches multi-row locks against.
fn parse_dep_manifest(
    manifest_dir: &Path,
) -> Result<(String, String, Vec<String>, Vec<RegistryRequest>), DriverError> {
    let manifest_path = manifest_dir.join("Cargo.toml");
    let bytes = fs::read(&manifest_path)
        .map_err(|error| io_error(&format!("reading {}", manifest_path.display()), &error))?;
    let table: toml::Table = String::from_utf8_lossy(&bytes).parse().map_err(|error| {
        DriverError::Io(format!("{} is not TOML: {error}", manifest_path.display()))
    })?;
    let package = table
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| {
            DriverError::Io(format!("{} carries no [package]", manifest_path.display()))
        })?;
    let name = package
        .get("name")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            DriverError::Io(format!(
                "{} carries no package name",
                manifest_path.display()
            ))
        })?
        .to_owned();
    let edition = package
        .get("edition")
        .and_then(toml::Value::as_str)
        .unwrap_or("2015")
        .to_owned();
    let mut path_deps = Vec::new();
    let mut registry_deps: Vec<RegistryRequest> = Vec::new();
    if let Some(deps) = table.get("dependencies").and_then(toml::Value::as_table) {
        for (dep_name, value) in deps {
            let Some(decl) = value.as_table() else {
                continue;
            };
            if decl.get("path").and_then(toml::Value::as_str).is_some() {
                path_deps.push(dep_name.clone());
            } else {
                registry_deps.push((
                    dep_name.clone(),
                    decl.get("version")
                        .and_then(toml::Value::as_str)
                        .map(ToOwned::to_owned),
                ));
            }
        }
    }
    Ok((name, edition, path_deps, registry_deps))
}

/// Resolve the dependency graph a package's `[build-dependencies]`
/// declares, dependencies-first so the compile order links. A `path`
/// request resolves inside the checkout (the vendored-fixture shape); a
/// version request resolves through the registry half — the lock's pinned
/// registry row against the local cargo registry cache
/// ([`decide_registry_source`]), walked recursively over the dep's own
/// `[dependencies]` (a registry dep's registry deps resolve the same way).
///
/// # Errors
///
/// Returns [`DriverError::Io`] when a manifest is unreadable, and
/// [`DriverError::Ingest`] when a registry request the lock pins no
/// registry row for, or pins a version the local cache does not carry,
/// refuses honestly — or when the closure would link two versions of one
/// crate name under one `--extern`.
pub(crate) fn resolve_build_deps(
    root: &Path,
    manifest_dir: &Path,
    package: &str,
) -> Result<Vec<BuildDepPlan>, DriverError> {
    let manifest_path = manifest_dir.join("Cargo.toml");
    let bytes = fs::read(&manifest_path)
        .map_err(|error| io_error(&format!("reading {}", manifest_path.display()), &error))?;
    let table: toml::Table = String::from_utf8_lossy(&bytes).parse().map_err(|error| {
        DriverError::Io(format!("{} is not TOML: {error}", manifest_path.display()))
    })?;
    let build_deps = table
        .get("build-dependencies")
        .and_then(toml::Value::as_table);
    let Some(build_deps) = build_deps else {
        return Ok(Vec::new());
    };
    // Depth-first resolution: each dep's manifest declares its own deps; a
    // node is planned after its dependencies and never twice. Path nodes
    // dedup by crate name; registry nodes by name and version (a registry
    // closure can carry two versions of one name — which then refuses: one
    // crate name links per build script).
    let mut order: Vec<BuildDepPlan> = Vec::new();
    let mut path_seen: BTreeSet<String> = BTreeSet::new();
    let mut registry_seen: BTreeMap<String, String> = BTreeMap::new();
    // The registry half's context (§2.1 "Parse `Cargo.lock` … by
    // content"): the lock cargo resolved, and the extracted trees the local
    // registry cache carries per dep name. Loaded lazily — a pure-path
    // closure (the vendored-fixture shape) never touches them.
    let mut lock: Option<Lockfile> = None;
    let mut cache: BTreeMap<String, Vec<CacheSource>> = BTreeMap::new();
    for (dep_name, value) in build_deps {
        if let Some(path) = value
            .as_table()
            .and_then(|decl| decl.get("path"))
            .and_then(toml::Value::as_str)
        {
            resolve_build_dep(&manifest_dir.join(path), &mut order, &mut path_seen)?;
            continue;
        }
        if lock.is_none() {
            lock = Some(lockfile_of(root)?);
        }
        let lock = lock
            .as_ref()
            .expect("the registry half's lock loaded above");
        let version_req = value
            .as_table()
            .and_then(|decl| decl.get("version"))
            .and_then(toml::Value::as_str);
        let sources = cached_sources(dep_name, &mut cache)?;
        let source = decide_registry_source(dep_name, version_req, &lock.packages, &sources)?;
        resolve_registry_dep(
            source,
            lock,
            &mut order,
            &mut path_seen,
            &mut registry_seen,
            &mut cache,
        )?;
    }
    // One crate name links per build script: a closure mixing a path node
    // and a registry node of the same name would bind one `--extern` name
    // to two rlibs. (Registry-registry collisions refuse inside the walk;
    // path-path dedups by name.)
    let mut linked: BTreeSet<String> = BTreeSet::new();
    for plan in &order {
        if !linked.insert(plan.name.replace('-', "_")) {
            return Err(DriverError::Ingest(format!(
                "the build dependency closure of {package} carries two versions of {} (one \
                 crate name links per build script)",
                plan.name
            )));
        }
    }
    Ok(order)
}

/// One depth-first node of the build-dependency walk: resolve the dep's
/// manifest, plan its own path deps first, then file the dep itself. Dedup
/// is by crate name (two packages declaring the same dep compile it once).
fn resolve_build_dep(
    source: &Path,
    order: &mut Vec<BuildDepPlan>,
    seen: &mut BTreeSet<String>,
) -> Result<(), DriverError> {
    let canonical = source
        .canonicalize()
        .map_err(|error| io_error(&format!("resolving {}", source.display()), &error))?;
    // A path node's own version-only deps stay the path slice's flat
    // semantics (ignored — the vendored-fixture shape declares its closure
    // as path deps); the registry half's nodes walk theirs.
    let (name, edition, path_deps, _registry_deps) = parse_dep_manifest(&canonical)?;
    if seen.contains(&name) {
        return Ok(());
    }
    seen.insert(name.clone());
    for dep_name in &path_deps {
        // A dep's own path dep resolves relative to the dep's manifest dir.
        let dep_source = dep_path_of(&canonical, dep_name)?;
        resolve_build_dep(&dep_source, order, seen)?;
    }
    order.push(BuildDepPlan {
        name,
        source: canonical,
        edition,
        deps: path_deps,
    });
    Ok(())
}

/// The source dir one named path dependency of the manifest at `dir`
/// resolves to.
fn dep_path_of(dir: &Path, dep_name: &str) -> Result<PathBuf, DriverError> {
    let manifest_path = dir.join("Cargo.toml");
    let bytes = fs::read(&manifest_path)
        .map_err(|error| io_error(&format!("reading {}", manifest_path.display()), &error))?;
    let table: toml::Table = String::from_utf8_lossy(&bytes).parse().map_err(|error| {
        DriverError::Io(format!("{} is not TOML: {error}", manifest_path.display()))
    })?;
    let path = table
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .and_then(|deps| deps.get(dep_name))
        .and_then(toml::Value::as_table)
        .and_then(|decl| decl.get("path"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            DriverError::Io(format!(
                "{} names no path dependency {dep_name}",
                manifest_path.display()
            ))
        })?;
    Ok(dir.join(path))
}

/// One extracted source tree the local cargo registry cache carries: a
/// `<name>-<version>` dir under `$CARGO_HOME/registry/src/<index-hash>/` —
/// the tree cargo extracted and checksummed when it fetched the crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheSource {
    /// The crate name the tree was listed for.
    pub name: String,
    /// The crate version the tree carries (the dir name's tail).
    pub version: String,
    /// The extracted source dir.
    pub dir: PathBuf,
}

/// The registry half's resolution decision (sans-IO, the drive_* pattern —
/// §3.7): the lock's pinned registry row for `dep` against the extracted
/// trees the local cargo registry cache carries. Resolves the tree the
/// lock pins — and refuses, naming both versions, when the cache carries a
/// *neighboring* version: serving the neighboring tree would compile bytes
/// the lock never pinned, INV-01's missing-input bug (the planted control
/// pins this as the wrong-version detector).
///
/// The lock lookup rides the [`LockPackage`] rows §2.1's
/// `smelt_cas::Lockfile::parse` produces: the registry half resolves only
/// rows whose `source` is a registry — a patched or path-resolved row
/// carries its source inside the checkout and must be declared as a path
/// dep. A name the lock resolved to several registry versions pins only
/// when `version_req` names one exactly (the manifest's `version = "…"`
/// string); otherwise the resolution refuses — guessing a row among
/// several is the same missing-input bug at the lock level.
///
/// # Errors
///
/// Returns [`DriverError::Ingest`] when the lock pins no registry row for
/// `dep`, when it resolved several registry versions and `version_req`
/// names none exactly, or when it pins a version the cache does not carry
/// (the refusal names the pin and every version the cache does carry, with
/// the remedy).
pub fn decide_registry_source<'a>(
    dep: &str,
    version_req: Option<&str>,
    lock: &[LockPackage],
    cache: &'a [CacheSource],
) -> Result<&'a CacheSource, DriverError> {
    let rows: Vec<&LockPackage> = lock
        .iter()
        .filter(|row| {
            row.name == dep
                && row
                    .source
                    .as_deref()
                    .is_some_and(|source| source.starts_with("registry"))
        })
        .collect();
    let pin = match rows.as_slice() {
        [] => {
            return Err(DriverError::Ingest(format!(
                "the workspace Cargo.lock pins no registry package {dep} — a patched, git-, \
                 or path-resolved dep must be declared as a path dependency (the registry \
                 half resolves the lock's registry rows)"
            )));
        }
        [only] => *only,
        many => {
            let Some(req) = version_req else {
                let versions = many
                    .iter()
                    .map(|row| row.version.as_str())
                    .collect::<Vec<&str>>()
                    .join(", ");
                return Err(DriverError::Ingest(format!(
                    "the workspace Cargo.lock resolved several registry versions of {dep} \
                     ({versions}) — the registry half resolves unambiguous pins only, so \
                     the request must name one exactly (or vendor the dependency as a \
                     path dep)"
                )));
            };
            let Some(exact) = many.iter().find(|row| row.version == req) else {
                let versions = many
                    .iter()
                    .map(|row| row.version.as_str())
                    .collect::<Vec<&str>>()
                    .join(", ");
                return Err(DriverError::Ingest(format!(
                    "the workspace Cargo.lock resolved several registry versions of {dep} \
                     ({versions}) and the request {req} names none exactly — the registry \
                     half resolves unambiguous pins only (or vendor the dependency as a \
                     path dep)"
                )));
            };
            *exact
        }
    };
    if let Some(tree) = cache.iter().find(|tree| tree.version == pin.version) {
        return Ok(tree);
    }
    let mut cached_versions: Vec<&str> = cache.iter().map(|tree| tree.version.as_str()).collect();
    cached_versions.sort_unstable();
    cached_versions.dedup();
    let listed = if cached_versions.is_empty() {
        format!("no {dep} source tree")
    } else {
        format!("{dep} {}", cached_versions.join(", "))
    };
    Err(DriverError::Ingest(format!(
        "the lock pins {dep} {}, but the local cargo registry cache carries {listed} — \
         refusing rather than guessing a neighboring version (build the workspace with \
         cargo once to warm the cache, or vendor the dependency as a path dep)",
        pin.version
    )))
}

/// The workspace's resolved lock (§2.1): the registry half's version pins.
/// The lock cargo wrote at resolution time is the source of truth — the
/// driver never re-resolves.
///
/// # Errors
///
/// Returns [`DriverError::Ingest`] when the workspace carries no lock
/// (with the remedy) or the lock does not parse; [`DriverError::Io`] when
/// the file is unreadable.
fn lockfile_of(root: &Path) -> Result<Lockfile, DriverError> {
    let path = root.join("Cargo.lock");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DriverError::Ingest(format!(
                "the workspace carries no Cargo.lock at {} — the registry build-dep half \
                 resolves the lock cargo wrote (run cargo once to resolve it, or declare \
                 path dependencies)",
                path.display()
            )));
        }
        Err(error) => return Err(io_error(&format!("reading {}", path.display()), &error)),
    };
    Lockfile::parse(&bytes)
        .map_err(|error| DriverError::Ingest(format!("the workspace Cargo.lock: {error}")))
}

/// The extracted source trees the local cargo registry cache carries for
/// one dep name: the `<name>-<version>` dirs under
/// `$CARGO_HOME/registry/src/<index-hash>/` (`CARGO_HOME` env, else the
/// HOME-relative default cargo writes). A cache cargo never populated
/// yields an empty list — the resolution then refuses with the remedy, it
/// never reaches the network (the §4.3 local-only posture: the driver
/// vendors and fetches nothing). `pub`: the W36 normal-dependency closure
/// (pool.rs source resolution) and the xtask corpus ruling drive the same
/// walk.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when a directory walk fails, and
/// [`DriverError::Ingest`] when neither `CARGO_HOME` nor `HOME` names a
/// cache root.
pub fn registry_cache_sources(dep_name: &str) -> Result<Vec<CacheSource>, DriverError> {
    let cargo_home = match std::env::var_os("CARGO_HOME") {
        Some(home) => PathBuf::from(home),
        None => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(".cargo"),
            None => {
                return Err(DriverError::Ingest(
                    "the local cargo registry cache cannot be located: neither CARGO_HOME \
                     nor HOME is set"
                        .to_owned(),
                ));
            }
        },
    };
    let src = cargo_home.join("registry").join("src");
    let Ok(indices) = fs::read_dir(&src) else {
        // A cache cargo never populated: no trees — the resolution refuses
        // with the cache's remedy rather than reaching the network.
        return Ok(Vec::new());
    };
    let prefix = format!("{dep_name}-");
    let mut found = Vec::new();
    for index in indices {
        let index =
            index.map_err(|error| io_error(&format!("walking {}", src.display()), &error))?;
        let index = index.path();
        if !index.is_dir() {
            continue;
        }
        let trees = fs::read_dir(&index)
            .map_err(|error| io_error(&format!("walking {}", index.display()), &error))?;
        for tree in trees {
            let tree = tree
                .map_err(|error| io_error(&format!("walking {}", index.display()), &error))?
                .path();
            if !tree.is_dir() {
                continue;
            }
            let Some(name) = tree.file_name().and_then(std::ffi::OsStr::to_str) else {
                continue;
            };
            let Some(version) = name.strip_prefix(&prefix) else {
                continue;
            };
            // The tail is the version only if it parses as one: a dep named
            // `foo` must not claim a `foo-bar-1.0.0` tree (another crate
            // whose name shares the prefix).
            if !version
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_digit())
            {
                continue;
            }
            found.push(CacheSource {
                name: dep_name.to_owned(),
                version: version.to_owned(),
                dir: tree,
            });
        }
    }
    found.sort_by(|a, b| a.version.cmp(&b.version));
    Ok(found)
}

/// The cache rows for one dep name, listed once per name per resolution.
///
/// # Errors
///
/// Propagates [`registry_cache_sources`]' failures.
fn cached_sources(
    dep_name: &str,
    cache: &mut BTreeMap<String, Vec<CacheSource>>,
) -> Result<Vec<CacheSource>, DriverError> {
    if let Some(sources) = cache.get(dep_name) {
        return Ok(sources.clone());
    }
    let sources = registry_cache_sources(dep_name)?;
    cache.insert(dep_name.to_owned(), sources.clone());
    Ok(sources)
}

/// One depth-first node of the registry half's walk: resolve the dep's
/// manifest out of its cache tree, plan its own deps first (path deps out
/// of the checkout, registry deps through the lock + cache), then file the
/// dep itself. Dedup is by crate name and version — a registry closure can
/// carry two versions of one name, which refuses (one crate name links per
/// build script).
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the dep's manifest is unreadable, and
/// propagates the resolution's [`DriverError::Ingest`] refusals.
fn resolve_registry_dep(
    source: &CacheSource,
    lock: &Lockfile,
    order: &mut Vec<BuildDepPlan>,
    path_seen: &mut BTreeSet<String>,
    registry_seen: &mut BTreeMap<String, String>,
    cache: &mut BTreeMap<String, Vec<CacheSource>>,
) -> Result<(), DriverError> {
    let canonical = source
        .dir
        .canonicalize()
        .map_err(|error| io_error(&format!("resolving {}", source.dir.display()), &error))?;
    let (name, edition, path_deps, registry_requests) = parse_dep_manifest(&canonical)?;
    let extern_name = name.replace('-', "_");
    if let Some(planned) = registry_seen.get(&extern_name) {
        if *planned == source.version {
            return Ok(());
        }
        return Err(DriverError::Ingest(format!(
            "the build dependency closure needs two versions of {name} ({planned} and {}) — \
             one crate name links per build script",
            source.version
        )));
    }
    registry_seen.insert(extern_name, source.version.clone());
    for path_dep in &path_deps {
        // A dep's own path dep resolves relative to the dep's manifest dir.
        let dep_source = dep_path_of(&canonical, path_dep)?;
        resolve_build_dep(&dep_source, order, path_seen)?;
    }
    // The node's resolved closure is the LOCK row's dependency list — the
    // manifest's table over-approximates it (optional and target-gated deps
    // the resolution did not enable are declared but never resolved). Only
    // the requests the row lists walk; the rest never compiled.
    let resolved = lock
        .packages
        .iter()
        .find(|row| row.name == source.name && row.version == source.version)
        .ok_or_else(|| {
            DriverError::Ingest(format!(
                "the workspace Cargo.lock carries no row for {name} {} (the registry half \
                 resolved its tree from the cache)",
                source.version
            ))
        })?;
    let resolved_names: BTreeSet<&str> = resolved
        .dependencies
        .iter()
        .map(|dep| dep.name.as_str())
        .collect();
    let mut walked = Vec::new();
    for (registry_dep, version_req) in &registry_requests {
        if !resolved_names.contains(registry_dep.as_str()) {
            continue;
        }
        let sources = cached_sources(registry_dep, cache)?;
        let pinned = decide_registry_source(
            registry_dep,
            version_req.as_deref(),
            &lock.packages,
            &sources,
        )?;
        resolve_registry_dep(pinned, lock, order, path_seen, registry_seen, cache)?;
        walked.push(registry_dep.clone());
    }
    let mut deps = path_deps;
    deps.extend(walked);
    order.push(BuildDepPlan {
        name,
        source: canonical,
        edition,
        deps,
    });
    Ok(())
}

/// The host binary path the worker compiles `build.rs` to.
#[must_use]
fn host_bin_path(smelt_dir: &Path, package: &str) -> PathBuf {
    smelt_dir
        .join("build-host")
        .join(format!("{package}-build"))
}

/// Discover the build scripts the workspace carries (graph ingestion, §0
/// placement): for every scheduled lib unit whose package has a `build.rs`
/// in the checkout, read it into the shared arena and record a plan keyed by
/// the reader lib unit's graph index. The arena insert is content-addressed
/// and idempotent; the caller commits before the execution pass.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when a `build.rs` is present but unreadable,
/// and propagates the arena's insert failure.
pub(crate) fn discover(
    root: &Path,
    graph_units: &[smelt_cas::Unit],
    lib_units: &[usize],
    arena: &mut MappedStore,
) -> Result<BTreeMap<usize, BuildScriptPlan>, DriverError> {
    let mut plans: BTreeMap<usize, BuildScriptPlan> = BTreeMap::new();
    for &index in lib_units {
        let unit = &graph_units[index];
        // W49: the script's tree is wherever the unit's source resolves —
        // the checkout's member dir (the fixture corpora: the package's own
        // directory; a real workspace: its member path), or the registry
        // cache's extracted tree (W36's pinned resolution). The fixture
        // shape stays first so every earlier caller is unchanged.
        let script_dir = script_dir_of(root, unit)?;
        let Some(script_dir) = script_dir else {
            continue;
        };
        let script_path = script_dir.join("build.rs");
        if !script_path.is_file() {
            continue;
        }
        let bytes = fs::read(&script_path)
            .map_err(|error| io_error(&format!("reading {}", script_path.display()), &error))?;
        let script_key = Key::of(&bytes);
        if !arena.contains(&script_key)? {
            arena.insert(script_key, Tag::Blob.pack(false), &bytes)?;
        }
        // W49: the script's include surface — the whole tree the script
        // sits in, each file at its canonical VFS path under the script's
        // prefix. The build.rs itself leads.
        let prefix = script_name_of(&unit.package);
        let script_prefix = prefix.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut sources = BTreeMap::from([(prefix.clone(), script_key)]);
        for relative in walk_tree_files(&script_dir, Path::new(""))? {
            let bytes = fs::read(script_dir.join(&relative))
                .map_err(|error| io_error(&format!("reading {}", relative.display()), &error))?;
            let key = Key::of(&bytes);
            if !arena.contains(&key)? {
                arena.insert(key, Tag::Blob.pack(false), &bytes)?;
            }
            sources.insert(script_prefix.join(&relative), key);
        }
        plans.insert(
            index,
            BuildScriptPlan {
                package: unit.package.clone(),
                script_key,
                script_name: script_name_of(&unit.package),
                reader: index,
                dir: script_dir,
                sources,
            },
        );
    }
    Ok(plans)
}

/// Every regular file under `dir`, as paths relative to it, in sorted
/// order — a deterministic walk so the script's ingested surface never
/// depends on the filesystem's enumeration order (W49).
fn walk_tree_files(dir: &Path, prefix: &Path) -> Result<Vec<PathBuf>, DriverError> {
    let entries = fs::read_dir(dir)
        .map_err(|error| io_error(&format!("walking {}", dir.display()), &error))?;
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| io_error(&format!("walking {}", dir.display()), &error))?;
        let path = entry.path();
        let name = path
            .file_name()
            .map(PathBuf::from)
            .ok_or_else(|| DriverError::Io(format!("{} has no file name", path.display())))?;
        let relative = prefix.join(&name);
        let file_type = entry
            .file_type()
            .map_err(|error| io_error(&format!("walking {}", path.display()), &error))?;
        if file_type.is_dir() {
            subdirs.push((path, relative));
        } else if file_type.is_file() {
            files.push(relative);
        }
    }
    subdirs.sort();
    for (path, relative) in subdirs {
        for inner in walk_tree_files(&path, &relative)? {
            files.push(inner);
        }
    }
    files.sort();
    Ok(files)
}

/// The tree directory one lib unit's `build.rs` lives in, mirroring
/// [`crate::pool`]'s source resolution: the declared-path map, the
/// fixture-shaped `root/<package>` directory, then the registry cache's
/// pinned tree. `None` when the package resolves nowhere (the build-script
/// pass never guesses a tree).
fn script_dir_of(root: &Path, unit: &smelt_cas::Unit) -> Result<Option<PathBuf>, DriverError> {
    // The checkout-local tree answers first: the registry cache's walk
    // stats every tree in `~/.cargo/registry/src` (thousands of entries on
    // a real host) and a local package never has to pay for it.
    let package_dir = root.join(&unit.package);
    if package_dir.join("Cargo.toml").is_file() {
        return Ok(package_dir
            .join("build.rs")
            .is_file()
            .then_some(package_dir));
    }
    if let Some(dir) = registry_cache_sources(&unit.package)?
        .into_iter()
        .find(|tree| tree.version == unit.version)
        .map(|tree| tree.dir)
        .filter(|dir| dir.join("Cargo.toml").is_file() && dir.join("build.rs").is_file())
    {
        return Ok(Some(dir));
    }
    Ok(None)
}

/// Load the stored prior record for `package`, when one is on file.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store fails, or when a
/// stored record is corrupt (a short or mismatched body).
pub(crate) fn load_prior(
    records: &mut FileStore,
    package: &str,
) -> Result<Option<BuildScriptPrior>, DriverError> {
    let key = build_script_prior_key(package);
    let Some((tag, bytes)) = records.get(&key)? else {
        return Ok(None);
    };
    let (kind, _) = Tag::unpack(tag).ok_or_else(|| {
        DriverError::Io(format!(
            "the build-script prior for {package} has a bad tag"
        ))
    })?;
    if kind != Tag::Manifest {
        return Err(DriverError::Io(format!(
            "the build-script prior for {package} is not a manifest"
        )));
    }
    BuildScriptPrior::decode(&bytes)
        .map(Some)
        .map_err(|error| DriverError::Io(format!("the build-script prior for {package}: {error}")))
}

/// Store the prior record for `package` under its fixed-address key.
///
/// # Errors
///
/// Propagates the records store's insert failure.
pub(crate) fn store_prior(
    records: &mut FileStore,
    package: &str,
    prior: &BuildScriptPrior,
) -> Result<(), DriverError> {
    let key = build_script_prior_key(package);
    let bytes = prior.encode();
    // The record's key is its fixed address, not its content; the store
    // accepts a manifest under any key (it is not content-addressed).
    records.insert(key, Tag::Manifest.pack(false), &bytes)?;
    Ok(())
}

/// The current declared read-list for a build script: the script's own
/// content key (always an input — a changed script reruns) plus the content
/// keys of every `cargo:rerun-if-changed` file and every
/// `cargo:rerun-if-env-changed` value the prior run recorded, re-hashed
/// against the current checkout. Files are resolved relative to the
/// package; env values are read from the sandboxed whitelist the spawn
/// would set (empty when unset).
fn current_declared(plan: &BuildScriptPlan, prior: &BuildScriptPrior, root: &Path) -> ReadList {
    let mut declared = ReadList::new();
    declared.push(Group::Source, plan.script_key);
    for (path, _) in &prior.declared_files {
        let full = root.join(&plan.package).join(path);
        let bytes = fs::read(&full).unwrap_or_default();
        declared.push(Group::Source, Key::of(&bytes));
    }
    for (name, _) in &prior.declared_envs {
        let value = sandbox_env(name, plan, plan.dir.as_path()).unwrap_or_default();
        declared.push(Group::Env, Key::of(value.as_bytes()));
    }
    declared
}

/// The sandboxed env whitelist a build-script spawn gets (§3.2 "Run
/// sandboxed"): `OUT_DIR`, the manifest dir, and the cargo package facts.
/// A declared `cargo:rerun-if-env-changed=NAME` records the value this
/// whitelist would set for `NAME` (empty when unset) — the only env the
/// sandboxed script can observe.
fn sandbox_env(name: &str, plan: &BuildScriptPlan, root: &Path) -> Option<String> {
    match name {
        "OUT_DIR" => None, // the spawn names a fresh temp dir; not a keyed input
        "CARGO_MANIFEST_DIR" => Some(root.join(&plan.package).display().to_string()),
        "CARGO_PKG_NAME" => Some(plan.package.clone()),
        _ => std::env::var(name).ok(),
    }
}

/// Drive the §3.2 rerun decision for one build script: wrap
/// [`smelt_cas::drive_rerun`] as the decision layer. `joined` carries the
/// INV-01 plant (`false` drops the `OUT_DIR` join from the reader's key).
#[must_use]
pub fn decide(op: &RerunOp) -> RerunReport {
    drive_rerun(op)
}

/// Execute one build script: decide rerun-or-reuse through [`decide`], and
/// on a rerun compile the `build.rs` to a host binary through a real worker,
/// spawn it as a real sandboxed process, parse its `cargo:` directives,
/// store the `OUT_DIR` contents in the CAS, and join the `OUT_DIR` digest
/// into the reader's key. On a reuse, serve the cached `OUT_DIR` from the
/// CAS without spawning.
///
/// # Errors
///
/// The shared execution context one build-script run drives over: the
/// checkout root, the CAS arena (path + mapping), the driver binary, the
/// build dir, the worker count, and the incremental dir. Grouped so
/// [`execute`] stays under the `too_many_arguments` complexity threshold
/// without an inline allow (the allow-scan gate forbids those).
pub(crate) struct BuildScriptExec<'a> {
    /// The workspace root (the checkout the build script reads its declared
    /// inputs from, relative to its package).
    pub root: &'a Path,
    /// The shared CAS arena file path the build-script compile's worker
    /// reopens, and the §3.3 `cc`-shim reopens to store/restore native
    /// objects (W33).
    pub arena_path: &'a Path,
    /// The records store file path the §3.3 `cc`-shim's native ledger lives
    /// in (W33).
    pub records_path: &'a Path,
    /// The driver binary to spawn the compile worker from, and the `cc-shim`
    /// subcommand the build-script spawn's `CC` env points at (W33).
    pub driver: &'a Path,
    /// The build dir (`<root>/target/smelt`) the host binary, the temp
    /// `OUT_DIR`, and the canonical reader `OUT_DIR` live under.
    pub smelt_dir: &'a Path,
    /// The per-root RAM incremental dir the compile worker compiles with.
    pub incremental: &'a Path,
    /// How many workers the compile pool may hold.
    pub worker_count: usize,
    /// The profile the build rides: the `OPT_LEVEL`/`DEBUG` facts the
    /// sandboxed spawn carries (a `cc`-crate build dependency reads both —
    /// §3.2's "the cargo manifest dir and package facts only" whitelist
    /// carries the target facts cargo would provide).
    pub profile: Profile,
    /// The real `cc` compiler the §3.3 shim delegates to on a cache miss
    /// (W33). Resolved through `PATH`; defaults to `cc`.
    pub cc: &'a str,
}

/// The host triple the sandboxed spawn's `TARGET`/`HOST` facts carry: one
/// `rustc -vV` per process, cached. Real cargo derives the build-script
/// env's target facts the same way, and a `cc`-crate build dependency reads
/// them to configure its compile — the §3.2 whitelist names "the cargo
/// manifest dir and package facts", and the target facts are package facts.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when `rustc` cannot be run (the driver
/// always runs under a toolchain that ships it) or its verbose header
/// carries no `host:` line.
fn host_triple() -> Result<&'static str, DriverError> {
    static HOST: OnceLock<Result<String, String>> = OnceLock::new();
    let triple = HOST.get_or_init(|| {
        let output = Command::new("rustc")
            .arg("-vV")
            .output()
            .map_err(|error| format!("running rustc -vV: {error}"))?;
        if !output.status.success() {
            return Err(format!("rustc -vV exited {}", output.status));
        }
        String::from_utf8(output.stdout)
            .map_err(|error| format!("rustc -vV printed non-UTF-8 output: {error}"))?
            .lines()
            .find_map(|line| line.strip_prefix("host: ").map(ToOwned::to_owned))
            .ok_or_else(|| "rustc -vV carried no `host:` line".to_owned())
    });
    match triple {
        Ok(triple) => Ok(triple.as_str()),
        Err(message) => Err(DriverError::Io(message.clone())),
    }
}

/// Returns [`DriverError::Worker`] when the build-script compile fails,
/// [`DriverError::Io`] when the spawn, the `OUT_DIR` harvest, or a store
/// insert fails.
pub(crate) fn execute(
    plan: &BuildScriptPlan,
    prior: Option<&BuildScriptPrior>,
    exec: &BuildScriptExec<'_>,
    arena: &mut MappedStore,
    reader_unit_key: Key,
) -> Result<BuildScriptRun, DriverError> {
    // The decision layer (§3.2): the prior's declared read-list against the
    // current one. No prior ⇒ the first run must execute to discover the
    // declarations.
    let (rerun, decision) = match prior {
        None => (true, None),
        Some(prior) => {
            let declared = current_declared(plan, prior, exec.root);
            let op = RerunOp {
                script: plan.script_key,
                unit: reader_unit_key,
                prior: Some(prior.declared_readlist()),
                declared,
                out_dir: prior.out_dir,
                stale: false,
                joined: true,
            };
            let report = decide(&op);
            (report.rerun, Some(report))
        }
    };

    let reader_out = reader_out_dir(exec.smelt_dir, &plan.package);

    let (ran, new_prior) = if rerun {
        // The build dependencies compile first (§3.2 slice): every path
        // dependency the package's `[build-dependencies]` declares — and
        // their own path deps, dependencies-first — compiles to a host rlib
        // through a real worker, and the `--extern` pairs bind them into
        // the script compile. The reuse path skips the walk: the deps ride
        // the script's own lifecycle (they only matter when the script
        // runs, and the fixture pins them vendored).
        let build_deps = resolve_build_deps(exec.root, &plan.dir, &plan.package)?;
        let mut externs: Vec<(String, PathBuf)> = Vec::new();
        for dep in &build_deps {
            externs.push(compile_build_dep(dep, &externs, exec, arena)?);
        }
        // Compile build.rs to a host binary through a real worker (stock
        // rustc, the same compiler_entrypoint loop every lib unit rides).
        let host_bin = host_bin_path(exec.smelt_dir, &plan.package);
        fs::create_dir_all(host_bin.parent().expect("the host bin path has a parent"))
            .map_err(|error| io_error("the build-host dir failed", &error))?;
        compile_script(
            plan,
            exec.arena_path,
            exec.driver,
            exec.worker_count,
            &host_bin,
            exec.incremental,
            &externs,
        )?;
        // SPAWN the host binary as a real sandboxed process: a fresh
        // OUT_DIR temp dir, a restricted env, a captured stdout.
        let out_dir_tmp = exec.smelt_dir.join("build-tmp").join(format!(
            "{}-{}",
            plan.package,
            std::process::id()
        ));
        fs::create_dir_all(&out_dir_tmp)
            .map_err(|error| io_error("the build-script OUT_DIR failed", &error))?;
        let stdout = spawn_script(&host_bin, &out_dir_tmp, plan, exec)?;
        let directives = parse_directives(&stdout);
        let (rustc_cfgs, rustc_envs) = rustc_directives_of(&directives);
        // Harvest the OUT_DIR contents into the CAS (content-addressed),
        // and compute the digest that joins the reader's key.
        let files = harvest_out_dir(&out_dir_tmp, arena)?;
        let out_dir_key = out_dir_digest(&files);
        let (declared_files, declared_envs) = declared_from_run(plan, &directives);
        let prior = BuildScriptPrior {
            script: plan.script_key,
            declared_files,
            declared_envs,
            out_dir: out_dir_key,
            files,
            cfgs: rustc_cfgs,
            envs: rustc_envs,
        };
        // The temp OUT_DIR's bytes are now in the CAS; the reader's compile
        // reaches them through the VFS at the canonical path. The temp dir
        // is left for inspection and reaped by the build's gc cycle.
        (true, prior)
    } else {
        // Reuse: the cached OUT_DIR serves from the CAS without a spawn.
        let prior = prior.expect("a reuse carries a prior record").clone();
        (false, prior)
    };

    // The reader's extra sources: every OUT_DIR file at its canonical VFS
    // path, served from the CAS. The reader's env names that path as
    // OUT_DIR, so env!("OUT_DIR")/include! resolve through the arena.
    let mut reader_sources = Vec::with_capacity(new_prior.files.len());
    for (name, key) in &new_prior.files {
        reader_sources.push((reader_out.join(name), *key));
    }
    let mut reader_env = BTreeMap::new();
    reader_env.insert("OUT_DIR".to_owned(), reader_out.display().to_string());
    // W49: the script's `cargo:rustc-env` constants ride the reader's env
    // map (env!() reads them through the session) — a fresh run re-derives
    // them from its own stdout, a reuse serves what its prior recorded.
    for (name, value) in &new_prior.envs {
        reader_env.insert(name.clone(), value.clone());
    }
    let reader_cfgs = new_prior.cfgs.clone();

    // The reader key folds the OUT_DIR digest in (§3.2). The decision's
    // reader_key (when one ran) already carries the join; a reuse recomputes
    // it from the prior.
    let reader_key = decision
        .as_ref()
        .and_then(|report| report.reader_key)
        .unwrap_or_else(|| join_out_dir(&reader_unit_key, &new_prior.out_dir));

    let outcome = BuildScriptOutcome {
        package: plan.package.clone(),
        ran,
        rerun,
        unit_key: reader_unit_key,
        out_dir_key: new_prior.out_dir,
        reader_key,
    };
    Ok(BuildScriptRun {
        outcome,
        reader_sources,
        reader_env,
        reader_cfgs,
        prior: new_prior,
    })
}

/// Compile a package's `build.rs` to `host_bin` through a real worker: a
/// short-lived pool sends one `--crate-type bin` job, polls its outcome, and
/// shuts down. The script source is served from the shared CAS arena the
/// worker reopens at `arena_path`.
fn compile_script(
    plan: &BuildScriptPlan,
    arena_path: &Path,
    driver: &Path,
    worker_count: usize,
    host_bin: &Path,
    incremental: &Path,
    build_dep_externs: &[(String, PathBuf)],
) -> Result<(), DriverError> {
    let mut pool = Pool::new(driver, arena_path, incremental, worker_count.max(1));
    let mut args = vec![
        "--edition=2021".to_owned(),
        "--crate-name".to_owned(),
        format!("{}_build", plan.package.replace('-', "_")),
        "--crate-type".to_owned(),
        "bin".to_owned(),
        "--emit=link".to_owned(),
        "-o".to_owned(),
        host_bin.display().to_string(),
    ];
    // The §3.2 build-dependency slice: each compiled build dep binds as a
    // plain `--extern`, so a `cc`-crate build dependency's `cc::Build`
    // resolves against the rlib the worker just produced.
    for (name, rlib) in build_dep_externs {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", rlib.display()));
    }
    // The build-deps dir joins the search path so a dep's own dependencies
    // (e.g. `cc`'s `shlex`) resolve to the rlibs this build compiled, not a
    // same-named artifact the sysroot carries. The host binary lives under
    // `<smelt_dir>/build-host/`, so its grandparent is the smelt dir the
    // build-deps dir sits beside.
    let deps_dir = match host_bin.parent().and_then(Path::parent) {
        Some(dir) => dir.join("build-deps"),
        None => PathBuf::from("build-deps"),
    };
    args.push("-L".to_owned());
    args.push(format!("dependency={}", deps_dir.display()));
    args.push(plan.script_name.display().to_string());
    let job = Job {
        args,
        // W49: the script's whole include surface rides the job (the
        // `include!` siblings the script resolves).
        sources: plan.sources.clone(),
        outputs: vec![host_bin.to_path_buf()],
        plugin: None,
        // The compile-time package fact cargo sets for the script's own
        // rustc invocation: a `build.rs` reading `env!("CARGO_PKG_NAME")`
        // embeds ITS package's name, not whatever the driver process's env
        // happens to carry (a `cargo run` probe carries the driver crate's
        // name; the bare `smelt build` CLI carries none and the `env!`
        // fails the compile outright). The spawn whitelist (§3.2) serves
        // the same fact at script RUN time; the compile job serves it at
        // COMPILE time, so the host binary is keyed by the package's own
        // facts (content, not the driver's environment).
        env: BTreeMap::from([("CARGO_PKG_NAME".to_owned(), plan.package.clone())]),
        incremental: true,
    };
    pool.send(0, &job)?;
    let outcome = loop {
        if let Some((0, result)) = pool.poll(POLL_TICK) {
            break result.map_err(|error| io_error("the build-script worker died", &error))?;
        }
    };
    pool.shutdown()?;
    match outcome {
        Outcome::Ok(Report { outputs, .. }) => {
            if outputs.iter().any(|path| path == host_bin) {
                Ok(())
            } else {
                Err(DriverError::Worker(format!(
                    "the build script for {} compiled but produced no host binary",
                    plan.package
                )))
            }
        }
        Outcome::Fallback(reason, _timings) => Err(DriverError::Worker(format!(
            "the build script for {} fell back unexpectedly: {reason}",
            plan.package
        ))),
        Outcome::Err(message) => Err(DriverError::Worker(format!(
            "the build script for {} failed to compile: {message}",
            plan.package
        ))),
    }
}

/// Compile one build dependency to a host rlib through a real worker (the
/// §3.2 build-dependency slice): every `.rs` under the dep's `src/`
/// registers into the session VFS (a real crate's `mod` tree), the crate
/// root compiles from its real path, and the already-compiled deps bind as
/// `--extern` pairs so a `cc`-crate chain links in dependency order. The
/// rlib lands under `build-deps/` beside the build-host binaries.
///
/// # Errors
///
/// Returns [`DriverError::Worker`] when the dep compile fails and
/// [`DriverError::Io`] when a source is unreadable or a store insert fails.
fn compile_build_dep(
    dep: &BuildDepPlan,
    compiled_externs: &[(String, PathBuf)],
    exec: &BuildScriptExec<'_>,
    arena: &mut MappedStore,
) -> Result<(String, PathBuf), DriverError> {
    // The manifest's package name spells dashes; the crate name rustc binds
    // (and the extern name a dependent compiles against) is the `-`→`_`
    // form — the same normalization cargo's build-dependency compilation
    // applies.
    let crate_name = dep.name.replace('-', "_");
    let out = exec
        .smelt_dir
        .join("build-deps")
        .join(format!("lib{crate_name}.rlib"));
    fs::create_dir_all(out.parent().expect("the build-deps path has a parent"))
        .map_err(|error| io_error("the build-deps dir failed", &error))?;
    // Register every `.rs` the dep's src/ carries, keyed by content. A dep
    // that never opens a module file records no read, so registering the
    // whole tree is honest: the VFS only serves what the compile opens.
    let src_dir = dep.source.join("src");
    let mut sources: BTreeMap<PathBuf, Key> = BTreeMap::new();
    for (path, bytes) in collect_rs_sources(&src_dir)? {
        let key = Key::of(&bytes);
        if !arena.contains(&key)? {
            arena.insert(key, Tag::Blob.pack(false), &bytes)?;
        }
        sources.insert(path, key);
    }
    // The worker materializes out of the committed generation (§2.2.1): the
    // dep sources just inserted must seal before the pool's workers reopen
    // the arena. The commit is the publication point — an uncommitted
    // record is invisible to `Store::get` (INV-05), never half-served.
    arena.commit()?;
    arena.flush()?;
    let root = src_dir.join("lib.rs");
    if !sources.contains_key(&root) {
        return Err(DriverError::Io(format!(
            "the build dependency {} carries no src/lib.rs",
            dep.name
        )));
    }
    let mut args = vec![
        format!("--edition={}", dep.edition),
        "--crate-name".to_owned(),
        crate_name.clone(),
        "--crate-type".to_owned(),
        "rlib".to_owned(),
        "--emit=link".to_owned(),
        // The metadata tag disambiguates the dep's rlib from any same-named
        // artifact the sysroot ships (the pinned nightly's rustlib carries a
        // `shlex` rmeta for its own tools — an empty-metadata dep compile
        // collides and the loader serves the sysroot's copy, E0460). The
        // tag is stable per crate, so the recorded dependency hash matches
        // across the dep's compile and every dependent's compile.
        "-C".to_owned(),
        format!("metadata=smelt-builddep-{crate_name}"),
        "-o".to_owned(),
        out.display().to_string(),
    ];
    for (name, rlib) in compiled_externs {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", rlib.display()));
    }
    args.push(root.display().to_string());
    let job = Job {
        args,
        sources,
        outputs: vec![out.clone()],
        plugin: None,
        env: BTreeMap::new(),
        incremental: true,
    };
    let mut pool = Pool::new(
        exec.driver,
        exec.arena_path,
        exec.incremental,
        exec.worker_count.max(1),
    );
    pool.send(0, &job)?;
    let outcome = loop {
        if let Some((0, result)) = pool.poll(POLL_TICK) {
            break result.map_err(|error| io_error("the build-dep worker died", &error))?;
        }
    };
    pool.shutdown()?;
    match outcome {
        Outcome::Ok(report) => {
            if report.outputs.iter().any(|path| path == &out) {
                Ok((crate_name, out))
            } else {
                Err(DriverError::Worker(format!(
                    "the build dependency {} compiled but produced no rlib",
                    dep.name
                )))
            }
        }
        Outcome::Fallback(reason, _timings) => Err(DriverError::Worker(format!(
            "the build dependency {} fell back unexpectedly: {reason}",
            dep.name
        ))),
        Outcome::Err(message) => Err(DriverError::Worker(format!(
            "the build dependency {} failed to compile: {message}",
            dep.name
        ))),
    }
}

/// Every file under `dir`, recursively, with its bytes — the full read
/// surface a build dependency's compile may open: the `mod` tree's `.rs`
/// files, and the non-Rust files a source embeds (`cc` ships its C probe
/// templates beside its lib and `include_bytes!`s them). A file the compile
/// never opens records no read, so registering the whole tree is honest —
/// the VFS only serves what the session opens.
///
/// # Errors
///
/// Returns the walk's IO failure.
fn collect_rs_sources(dir: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>, DriverError> {
    let mut found = Vec::new();
    walk_rs(dir, &mut found)?;
    Ok(found)
}

fn walk_rs(dir: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) -> Result<(), DriverError> {
    let entries = fs::read_dir(dir)
        .map_err(|error| io_error(&format!("walking {}", dir.display()), &error))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| io_error(&format!("walking {}", dir.display()), &error))?;
        let path = entry.path();
        if path.is_dir() {
            walk_rs(&path, found)?;
        } else {
            let bytes = fs::read(&path)
                .map_err(|error| io_error(&format!("reading {}", path.display()), &error))?;
            found.push((path, bytes));
        }
    }
    Ok(())
}

/// Spawn the compiled build-script binary as a real sandboxed process: a
/// fresh `OUT_DIR`, a restricted env (the cargo manifest dir and package
/// facts only), the package dir as the cwd (so relative
/// `cargo:rerun-if-changed` paths and the script's own file reads resolve),
/// and a captured stdout. The §3.3 `cc`-shim env (W33) is injected when the
/// exec carries the CAS paths, so a build script whose `cc`-crate build
/// dependency compiles a `.c` routes every native compile through the CAS.
/// Returns the stdout the script printed.
/// The absolute rustc binary this driver's PATH carries — the toolchain
/// the worker sessions compile under, resolved once per script spawn.
fn rustc_on_path() -> Option<PathBuf> {
    let dirs = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&dirs) {
        let candidate = dir.join("rustc");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn spawn_script(
    host_bin: &Path,
    out_dir: &Path,
    plan: &BuildScriptPlan,
    exec: &BuildScriptExec<'_>,
) -> Result<String, DriverError> {
    let manifest_dir = plan.dir.clone();
    // The target facts cargo provides a real build script: the host triple
    // (one `rustc -vV` per process, cached) and the profile's opt/debug. A
    // `cc`-crate build dependency reads all four to configure its compile;
    // without them the crate's own facts fail to resolve (§3.2 whitelist
    // fidelity: the facts are cargo's build-script surface, not a leak).
    let host = host_triple()?;
    let (opt_level, debug) = match exec.profile {
        Profile::Dev => ("0", "true"),
        Profile::Release => ("2", "false"),
    };
    // W49: the toolchain's own rustc, resolved once per script spawn.
    let rustc_bin = rustc_on_path().unwrap_or_else(|| PathBuf::from("rustc"));
    let mut command = Command::new(host_bin);
    command
        .current_dir(&manifest_dir)
        .env_clear()
        // The sandboxed whitelist (§3.2 "Run sandboxed"): the OUT_DIR the
        // driver names, the manifest dir and package facts a cargo build
        // script expects, and a minimal PATH for any tool it shells out to.
        .env("OUT_DIR", out_dir)
        .env("CARGO_MANIFEST_DIR", &manifest_dir)
        .env("CARGO_PKG_NAME", &plan.package)
        .env("CARGO_PKG_VERSION", "0.0.0")
        .env("TARGET", host)
        .env("HOST", host)
        .env("OPT_LEVEL", opt_level)
        .env("DEBUG", debug)
        // W49: the compiler a build script probes (`libc`'s and `anyhow`'s
        // version checks shell `rustc --version`) — cargo passes `RUSTC`
        // and keeps the toolchain on the script's PATH. The driver resolves
        // the toolchain's own rustc from ITS PATH (the env var cargo sets
        // for its own scripts does not reach this process) and serves the
        // same toolchain the worker sessions compile under.
        // The `CARGO_CFG_*` target facts cargo provides (`serde_json`'s
        // build script reads the arch and pointer width to pick its limb
        // width) — the same facts the host triple composes from.
        .env("CARGO_CFG_TARGET_ARCH", std::env::consts::ARCH)
        .env("CARGO_CFG_TARGET_OS", std::env::consts::OS)
        .env("CARGO_CFG_TARGET_FAMILY", std::env::consts::FAMILY)
        .env(
            "CARGO_CFG_TARGET_ENV",
            match std::env::consts::DLL_SUFFIX {
                ".dll" => "msvc",
                _ => "gnu",
            },
        )
        .env("CARGO_CFG_TARGET_ENDIAN", "little")
        .env(
            "CARGO_CFG_TARGET_POINTER_WIDTH",
            match std::env::consts::ARCH {
                "x86_64" | "aarch64" | "powerpc64" | "s390x" | "riscv64gc" | "loongarch64" => "64",
                _ => "32",
            },
        )
        .env(
            "CARGO_CFG_UNIX",
            if std::env::consts::FAMILY == "unix" {
                "1"
            } else {
                ""
            },
        )
        .env(
            "CARGO_CFG_WINDOWS",
            if std::env::consts::OS == "windows" {
                "1"
            } else {
                ""
            },
        )
        .env("RUSTC", &rustc_bin)
        .env(
            "PATH",
            format!(
                "{}:/usr/bin:/bin",
                rustc_bin
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default()
                    .display()
            ),
        );
    // §3.3 W33: inject the `cc`-shim as `CC` so the build script's `cc`-crate
    // build dependency routes every native compile through the CAS. The shim
    // reopens the arena (to store/restore the `.o`) and the records store
    // (the native ledger), and delegates to the real `cc` on a cache miss.
    let shim = crate::native::shim_env(exec.driver, exec.arena_path, exec.records_path, exec.cc);
    for (name, value) in shim {
        command.env(name, value);
    }
    let output = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|error| {
            io_error(
                &format!(
                    "the build-script process failed to spawn (bin {} / cwd {})",
                    host_bin.display(),
                    manifest_dir.display()
                ),
                &error,
            )
        })?;
    if !output.status.success() {
        return Err(DriverError::Worker(format!(
            "the build script for {} exited {}",
            plan.package, output.status
        )));
    }
    String::from_utf8(output.stdout).map_err(|error| {
        DriverError::Io(format!(
            "the build script for {} printed non-UTF-8 stdout: {error}",
            plan.package
        ))
    })
}

/// One parsed `cargo:` directive the build script printed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Directive {
    /// `cargo:rerun-if-changed=<path>` — a file whose change reruns.
    RerunIfChanged(String),
    /// `cargo:rerun-if-env-changed=<name>` — an env value whose change reruns.
    RerunIfEnvChanged(String),
    /// `cargo:rustc-cfg=<cfg>` — a cfg the reader compiles with (W49:
    /// `serde_json`'s `fast_arithmetic` shape — a registry build script's
    /// cfg is load-bearing when no source fallback exists).
    RustcCfg(String),
    /// `cargo:rustc-env=<name>=<value>` — an env constant the reader's
    /// `env!()` reads (W49).
    RustcEnv(String, String),
}

/// Parse the `cargo:` directives a build script's stdout carries. Only the
/// two §3.2 declarations are keyed; other `cargo:` lines (warnings, rustc-
/// flags, …) are not inputs and are dropped.
fn parse_directives(stdout: &str) -> Vec<Directive> {
    let mut directives = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("cargo:") else {
            continue;
        };
        if let Some(path) = rest.strip_prefix("rerun-if-changed=") {
            directives.push(Directive::RerunIfChanged(path.to_owned()));
        } else if let Some(name) = rest.strip_prefix("rerun-if-env-changed=") {
            directives.push(Directive::RerunIfEnvChanged(name.to_owned()));
        } else if let Some(cfg) = rest.strip_prefix("rustc-cfg=") {
            directives.push(Directive::RustcCfg(cfg.to_owned()));
        } else if let Some((name, value)) = rest
            .strip_prefix("rustc-env=")
            .and_then(|env| env.split_once('='))
        {
            directives.push(Directive::RustcEnv(name.to_owned(), value.to_owned()));
        }
    }
    directives
}

/// Length-prefix a string list into the prior record's body (W49).
fn encode_str_list(out: &mut Vec<u8>, items: &[String]) {
    out.extend_from_slice(&(items.len() as u64).to_le_bytes());
    for item in items {
        out.extend_from_slice(&(item.len() as u64).to_le_bytes());
        out.extend_from_slice(item.as_bytes());
    }
}

/// Length-prefix a string-pair list into the prior record's body (W49).
fn encode_str_pairs(out: &mut Vec<u8>, items: &[(String, String)]) {
    out.extend_from_slice(&(items.len() as u64).to_le_bytes());
    for (name, value) in items {
        out.extend_from_slice(&(name.len() as u64).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }
}

fn take_bytes<'a>(bytes: &'a [u8], cursor: &mut usize, count: usize) -> Result<&'a [u8], String> {
    let end = cursor
        .checked_add(count)
        .ok_or_else(|| "the prior record's length overflows".to_owned())?;
    if end > bytes.len() {
        return Err("the prior record ended mid-list".to_owned());
    }
    let slice = &bytes[*cursor..end];
    *cursor = end;
    Ok(slice)
}

fn take_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, String> {
    let raw = take_bytes(bytes, cursor, 8)?;
    let mut raw8 = [0_u8; 8];
    raw8.copy_from_slice(raw);
    Ok(u64::from_le_bytes(raw8))
}

fn decode_str_list(bytes: &[u8], cursor: &mut usize) -> Result<Vec<String>, String> {
    let count = take_u64(bytes, cursor)?;
    let mut items = Vec::new();
    for _ in 0..count {
        let len = usize::try_from(take_u64(bytes, cursor)?)
            .map_err(|_| "the prior record's length overflows usize".to_owned())?;
        let raw = take_bytes(bytes, cursor, len)?;
        items.push(
            String::from_utf8(raw.to_vec()).map_err(|_| "a cfg name is not UTF-8".to_owned())?,
        );
    }
    Ok(items)
}

fn decode_str_pairs(bytes: &[u8], cursor: &mut usize) -> Result<Vec<(String, String)>, String> {
    let count = take_u64(bytes, cursor)?;
    let mut items = Vec::new();
    for _ in 0..count {
        let len = usize::try_from(take_u64(bytes, cursor)?)
            .map_err(|_| "the prior record's length overflows usize".to_owned())?;
        let name = String::from_utf8(take_bytes(bytes, cursor, len)?.to_vec())
            .map_err(|_| "an env name is not UTF-8".to_owned())?;
        let len = usize::try_from(take_u64(bytes, cursor)?)
            .map_err(|_| "the prior record's length overflows usize".to_owned())?;
        let value = String::from_utf8(take_bytes(bytes, cursor, len)?.to_vec())
            .map_err(|_| "an env value is not UTF-8".to_owned())?;
        items.push((name, value));
    }
    Ok(items)
}

/// The `cargo:rustc-cfg` names and `cargo:rustc-env` constants one script
/// run's directives carry (W49) — the reader's argv fold and env fold.
fn rustc_directives_of(directives: &[Directive]) -> (Vec<String>, Vec<(String, String)>) {
    let cfgs = directives
        .iter()
        .filter_map(|directive| match directive {
            Directive::RustcCfg(cfg) => Some(cfg.clone()),
            _ => None,
        })
        .collect();
    let envs = directives
        .iter()
        .filter_map(|directive| match directive {
            Directive::RustcEnv(name, value) => Some((name.clone(), value.clone())),
            _ => None,
        })
        .collect();
    (cfgs, envs)
}

/// A name→content-key list: the shape the declared files, declared envs,
/// and `OUT_DIR` file manifest all share. Factored out so a pair of them
/// (the declared files and envs a run records) is not a `clippy::
/// type_complexity` eyesore at every signature.
type NamedKeys = Vec<(String, Key)>;

/// The declared paths and env names a fresh run records, each with the
/// content/value digest it hashed against the current checkout: the list
/// the next build's `drive_rerun` re-hashes and diffs. The script's own
/// key is the always-input that leads the read-list; the files and envs
/// carry the names the read-list alone cannot recover.
fn declared_from_run(plan: &BuildScriptPlan, directives: &[Directive]) -> (NamedKeys, NamedKeys) {
    let mut files = Vec::new();
    let mut envs = Vec::new();
    for directive in directives {
        match directive {
            Directive::RerunIfChanged(path) => {
                let full = plan.dir.join(path);
                let bytes = fs::read(&full).unwrap_or_default();
                files.push((path.clone(), Key::of(&bytes)));
            }
            Directive::RerunIfEnvChanged(name) => {
                let value = sandbox_env(name, plan, plan.dir.as_path()).unwrap_or_default();
                envs.push((name.clone(), Key::of(value.as_bytes())));
            }
            // W49: the rustc-cfg/rustc-env directives are the reader's own
            // argv/env fold (carried on the prior), not rerun declarations.
            Directive::RustcCfg(_) | Directive::RustcEnv(_, _) => {}
        }
    }
    (files, envs)
}

/// Harvest every file under the real `OUT_DIR` into the CAS (content-
/// addressed under each file's BLAKE3), returning the manifest (canonical
/// name → content key) sorted by name so the digest is stable.
fn harvest_out_dir(
    out_dir: &Path,
    arena: &mut MappedStore,
) -> Result<Vec<(String, Key)>, DriverError> {
    let mut files: Vec<(String, Key)> = Vec::new();
    walk(out_dir, out_dir, &mut files, arena)?;
    files.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(files)
}

/// Walk a directory tree, inserting every regular file into the arena and
/// recording its name relative to `root_dir`.
fn walk(
    root_dir: &Path,
    dir: &Path,
    files: &mut Vec<(String, Key)>,
    arena: &mut MappedStore,
) -> Result<(), DriverError> {
    for entry in fs::read_dir(dir).map_err(|error| io_error("the OUT_DIR walk failed", &error))? {
        let entry = entry.map_err(|error| io_error("the OUT_DIR entry failed", &error))?;
        let path = entry.path();
        let filetype = entry
            .file_type()
            .map_err(|error| io_error("the OUT_DIR entry type failed", &error))?;
        if filetype.is_dir() {
            walk(root_dir, &path, files, arena)?;
        } else if filetype.is_file() {
            let bytes = fs::read(&path)
                .map_err(|error| io_error(&format!("reading {}", path.display()), &error))?;
            let key = Key::of(&bytes);
            if !arena.contains(&key)? {
                arena.insert(key, Tag::Blob.pack(false), &bytes)?;
            }
            let name = path
                .strip_prefix(root_dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            files.push((name, key));
        }
    }
    Ok(())
}

/// The `OUT_DIR` digest: [`Key::domain`] over the `OUT_DIR`'s files sorted by
/// name, so a rebuilt `OUT_DIR` (a changed or added file) moves the digest
/// and a byte-identical one does not. Mirrors `smelt_cas::rerun`'s
/// `OUT_DIR` join input.
#[must_use]
pub fn out_dir_digest(files: &[(String, Key)]) -> Key {
    let mut parts: Vec<Vec<u8>> = Vec::with_capacity(files.len() * 2);
    for (name, key) in files {
        parts.push(name.as_bytes().to_vec());
        parts.push(key.as_bytes().to_vec());
    }
    let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    Key::domain(OUT_DIR_LABEL, &refs)
}

fn take_key(bytes: &[u8], cursor: &mut usize) -> Result<Key, String> {
    let raw = take_raw(bytes, cursor, 32)?;
    let mut arr = [0_u8; 32];
    arr.copy_from_slice(raw);
    Ok(Key::from_bytes(arr))
}

fn take_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    let raw = take_raw(bytes, cursor, 4)?;
    let mut arr = [0_u8; 4];
    arr.copy_from_slice(raw);
    Ok(u32::from_le_bytes(arr))
}

fn take_raw<'a>(bytes: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    if *cursor + len > bytes.len() {
        return Err("the build-script prior record is short".to_owned());
    }
    let slice = &bytes[*cursor..*cursor + len];
    *cursor += len;
    Ok(slice)
}
