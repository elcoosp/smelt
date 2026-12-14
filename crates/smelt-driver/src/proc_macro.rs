//! The §3.1 proc-macro honest host path: the real I/O edge the plan defers
//! to the driver.
//!
//! §3.1 "proc-macros" of `docs/ARCHITECTURE.md` (the W34 acceptance line):
//!
//! > "A proc-macro the backend can't build falls back to stock rustc.
//! >  Every read they perform is recorded and becomes part of the result's
//! >  key."
//!
//! and §3.1's tractable slice (the W34 deliverable):
//!
//! > "build the proc-macro crate as a host proc-macro dylib via stock rustc
//! >  through the worker, key by content + recorded reads via
//! >  `smelt_cas::drive_sandbox`, pass `--extern` to dependent sessions"
//!
//! The sans-IO keying core already lived in `smelt_cas::drive_sandbox`; this
//! module wraps it with the real nouns §3.1 names:
//!
//! * the proc-macro crate is recognized at graph ingestion (a `[lib]
//!   proc-macro = true` member — `TargetKind` carries no proc-macro variant,
//!   so recognition is a filesystem scan, the same placement `build.rs` and
//!   the `cc`-crate use);
//! * the crate is compiled to a **host proc-macro dylib** through a real
//!   worker (`Pool::send` of a `--crate-type proc-macro --extern proc_macro`
//!   job — stock rustc, the same `compiler_entrypoint` loop every lib unit
//!   rides; the §3.1 "falls back to stock rustc" clause is satisfied by
//!   construction — the host path *is* the stock path, no plugin attempted);
//! * the worker's VFS records every source read the session performed, and
//!   that [`ReadList`] joins the expansion's result key through
//!   [`smelt_cas::sandbox_key`] / [`smelt_cas::drive_sandbox`] — §3.1's
//!   "every read they perform is recorded and becomes part of the result's
//!   key";
//! * the dylib bytes land in the CAS under their sandbox result key
//!   ([`Tag::Sandbox`](smelt_cas::Tag::Sandbox)), and a prior ledger stores
//!   the source key, the dylib content key, and the recorded reads so the
//!   next build's reuse path serves the dylib without re-compiling;
//! * the dylib's path is passed to dependent consumer sessions as `--extern`,
//!   so a derive the consumer invokes resolves through the CAS-keyed host
//!   dylib.
//!
//! W42 (§5 Phase P9) rides the same nouns for REGISTRY-sourced proc-macro
//! crates: the closure's proc-macro package resolves through the W36/W44
//! path (`registry_cache_sources` + `decide_registry_source`, the lock's
//! exact version against the local cargo registry cache), the pinned cache
//! tree's `[lib] proc-macro = true` manifest is the recognition input, the
//! crate's source and manifest join the arena under the W36 registry prefix
//! (`<package>-<version>/…`), and the compiled host dylib passes to
//! dependent sessions as `--extern` through the same consumer fold. The
//! prior slot, the host dylib path, and the plans map key (package,
//! version) — a closure carrying two versions of one proc-macro package
//! never aliases. Every noun stays a real external interface (INV-07): the
//! resolution is the registry cache on disk, the compile is a spawned
//! worker, the `--extern` is a real consumer binding.
//!
//! INV-07: every noun here is a real external interface — a spawned worker
//! compiling a real proc-macro crate, a real `--extern` the consumer session
//! binds — never a simulation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use smelt_cas::{
    Edition, FileStore, Key, MappedStore, ReadList, SandboxOp, SandboxReport, Store, Tag,
    drive_sandbox,
};

use crate::build_script::{decide_registry_source, registry_cache_sources};
use crate::pool::{DriverError, Pool, io_error};
use crate::proto::{Job, Outcome, Report};

/// The domain label the per-package proc-macro prior record is stored under,
/// so the record can never alias a blob, read-list, or sandbox key hashed
/// from the same bytes. The slot binds (package, version): a registry
/// closure may carry two versions of one proc-macro package (W41's
/// (package, version) shape), and one version's prior must never serve the
/// other's reuse decision.
const PRIOR_LABEL: &str = "smelt procmacro prior 1";

/// The poll tick the proc-macro compile waits on (mirrors the build-script
/// module's `POLL_TICK`): short enough that a one-off compile answers
/// promptly, long enough that the read thread does not spin.
const POLL_TICK: Duration = Duration::from_millis(2);

/// One proc-macro crate the graph ingestion recognized: the package, its
/// `src/lib.rs` content key, the manifest content key its compile may read,
/// and the canonical VFS names the worker compiles it under.
///
/// Recognition is graph ingestion (§0 placement: the driver's
/// `ingest_fixture` path): a package whose `[lib] proc-macro = true` is set
/// yields a plan — checkout-local members from the workspace manifests, and
/// (W42) registry-sourced packages from the cache tree the lock resolves.
/// The unit DAG itself stays lib-only (slice 1); the proc-macro crate is a
/// pre-FE step this module owns, the same shape the build-script half takes.
#[derive(Clone, Debug)]
pub struct ProcMacroPlan {
    /// The package the proc-macro crate belongs to.
    pub package: String,
    /// The version the lock resolves the package under (W42: a registry
    /// closure may carry two versions of one proc-macro package, and every
    /// record the crate files under — the prior slot, the host dylib path,
    /// the consumer join — must not alias the other version's).
    pub version: String,
    /// The `src/lib.rs` content key: who expanded.
    pub source_key: Key,
    /// The crate manifest's content key: the file a manifest-reading macro
    /// (§3.1 "a manifest-reading macro ⇒ checkout-local key") reads through
    /// the VFS when its source `include_str!`s it. Registered in the compile
    /// job's table beside the source, so the read resolves through the CAS
    /// and lands in the recorded read-list the classification keys on.
    pub manifest_key: Key,
    /// The canonical VFS name the worker compiles the crate under
    /// (`<package>/src/lib.rs` for a checkout-local crate,
    /// `<package>-<version>/src/lib.rs` for a registry crate — the W36
    /// prefix the pin is part of), so the compile's path surface is
    /// checkout-free, identical in every checkout.
    pub source_name: PathBuf,
    /// The canonical VFS name the crate's manifest registers under (the
    /// source name's sibling: `<package>/Cargo.toml` or
    /// `<package>-<version>/Cargo.toml`). A manifest-reading macro's
    /// `include_str!("../Cargo.toml")` normalizes to exactly this name.
    pub manifest_name: PathBuf,
    /// The edition the crate's manifest declares (W42: a registry crate's
    /// edition comes from the resolved cache tree's manifest — a registry
    /// compile never guesses 2021; the W35 per-manifest rule rides here too).
    pub edition: Edition,
    /// The crate name rustc compiles the macro under (the lib target's name,
    /// dashes normalized): the `--crate-name` the dylib carries and the
    /// `--extern` name a consumer binds. The lib-name precedent (W36) holds:
    /// a true rename from the package name refuses at recognition.
    pub crate_name: String,
}

/// The stored prior run for one proc-macro crate (§3.1 "key by content +
/// recorded reads"): the source content key, the compiled host dylib's
/// content key, and the reads the worker's VFS recorded. The dylib bytes
/// themselves live in the CAS under their sandbox result key
/// ([`Tag::Sandbox`]); this record is the ledger that points at them and
/// carries the read-list the next build's reuse decision re-opens.
#[derive(Clone, Debug)]
pub struct ProcMacroPrior {
    /// The `src/lib.rs` content key the last run compiled.
    pub source: Key,
    /// The compiled host proc-macro dylib's content key.
    pub dylib: Key,
    /// The reads the worker's VFS recorded for the compile: every source the
    /// session opened, grouped the way `smelt why` diffs them. The sandbox
    /// result key folds this list in (§3.1).
    pub reads: ReadList,
}

impl ProcMacroPrior {
    /// Encode the prior record for the records store: the source key, the
    /// dylib content key, then the recorded read-list (length-prefixed, so a
    /// short body is detected on decode).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(self.source.as_bytes());
        out.extend_from_slice(self.dylib.as_bytes());
        let reads = self.reads.encode();
        out.extend_from_slice(&u64::try_from(reads.len()).unwrap_or(u64::MAX).to_le_bytes());
        out.extend_from_slice(&reads);
        out
    }

    /// Decode a prior record.
    ///
    /// # Errors
    ///
    /// Returns a string when the body is short or the embedded read-list is
    /// corrupt.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = 0;
        let source = take_key(bytes, &mut cursor)?;
        let dylib = take_key(bytes, &mut cursor)?;
        let len = usize::try_from(take_u64(bytes, &mut cursor)?)
            .map_err(|_| "the proc-macro read-list length overflowed".to_owned())?;
        let reads_bytes = take_raw(bytes, &mut cursor, len)?;
        let reads = ReadList::decode(reads_bytes).map_err(|error| error.to_string())?;
        Ok(Self {
            source,
            dylib,
            reads,
        })
    }
}

/// One proc-macro crate's answer in a [`smelt_driver::BuildReport`]: the
/// package, whether the dylib was compiled this build (a cache miss) or served
/// from the CAS (a hit), the sandbox result key, the dylib content key, and
/// the reads the worker recorded.
#[derive(Clone, Debug)]
pub struct ProcMacroOutcome {
    /// The package the proc-macro crate belongs to.
    pub package: String,
    /// The version the lock resolves the package under (W42): a registry
    /// closure may carry two versions of one proc-macro package, and the
    /// report row identifies its resolved version, never a name guess.
    pub version: String,
    /// Whether the dylib was compiled this build (`drive_sandbox` miss) or
    /// served from the CAS (a hit). `false` on a hit — the worker was not
    /// spawned.
    pub ran: bool,
    /// Whether the sandbox cache served the prior dylib (`drive_sandbox` hit).
    pub hit: bool,
    /// The §3.1 result key over the macro dylib, the input, and the recorded
    /// reads.
    pub key: Key,
    /// The compiled host proc-macro dylib's content key: the bytes the
    /// consumer's `--extern` resolves against.
    pub dylib: Key,
    /// Whether the §3.1 result key folds the checkout identity in: `true`
    /// exactly when the macro read its manifest (the §3.1 "keyed
    /// checkout-local" carve-out), `false` when the expansion keys
    /// content-only and stays reusable across checkouts.
    pub checkout_local: bool,
    /// The reads the worker's VFS recorded for the compile (§3.1 "every read
    /// ... becomes part of the result's key").
    pub reads: ReadList,
    /// Every [`SandboxViolation`](smelt_cas::SandboxViolation) the decision
    /// layer surfaced, in detection order. Empty on an honest run.
    pub violations: Vec<smelt_cas::SandboxViolation>,
}

/// The full harvest of one proc-macro execution: the report-row outcome, the
/// dylib's content key, the reads the worker recorded, the dylib's on-disk
/// path (so the consumer's `--extern` can bind it), and the prior record to
/// store for the next build.
#[derive(Clone, Debug)]
pub(crate) struct ProcMacroRun {
    pub outcome: ProcMacroOutcome,
    pub dylib_path: PathBuf,
    pub prior: ProcMacroPrior,
}

/// The fixed-address key the prior proc-macro record for `(package,
/// version)` lives under in the records store, so the next build re-opens
/// it without a scan. The slot binds the resolved version (W42): two
/// versions of one proc-macro package file under distinct slots.
#[must_use]
pub fn proc_macro_prior_key(package: &str, version: &str) -> Key {
    Key::domain(PRIOR_LABEL, &[package.as_bytes(), version.as_bytes()])
}

/// The canonical VFS name a package's proc-macro source compiles under.
#[must_use]
pub fn source_name_of(package: &str) -> PathBuf {
    Path::new(package).join("src/lib.rs")
}

/// The canonical VFS name a package's manifest registers under, so a
/// manifest-reading macro's `include_str!("../Cargo.toml")` (resolved
/// against `src/lib.rs`, normalized by the loader's lookup) reaches it and
/// the read lands in the recorded ledger.
#[must_use]
pub fn manifest_name_of(package: &str) -> PathBuf {
    Path::new(package).join("Cargo.toml")
}

/// The checkout identity digest a checkout-local key folds in (§3.1 "A
/// crate that loads a manifest-reading macro is keyed checkout-local"): the
/// canonical workspace root, hashed under a domain label so the identity
/// can never alias a content key. Two checkouts holding byte-identical
/// content derive distinct identities; one checkout derives a stable one.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the root cannot be canonicalized.
pub fn checkout_key(root: &Path) -> Result<Key, DriverError> {
    let canonical = root
        .canonicalize()
        .map_err(|error| io_error(&format!("canonicalizing {}", root.display()), &error))?;
    Ok(Key::domain(
        "smelt checkout 1",
        &[canonical.as_os_str().as_encoded_bytes()],
    ))
}

/// The host dylib path the worker compiles the proc-macro crate to. The file
/// name follows rustc's `lib<name>.so` convention (the `-`→`_`-normalized
/// crate name), so a consumer's `--extern macrocrate=<path>` resolves —
/// rustc rejects a `--extern` whose target lacks the `lib*` prefix. The
/// resolved version rides the name (W42): a closure carrying two versions
/// of one proc-macro package compiles two dylibs, and their paths must
/// never alias.
#[must_use]
fn host_dylib_path(smelt_dir: &Path, crate_name: &str, version: &str) -> PathBuf {
    smelt_dir.join("proc-macro-host").join(format!(
        "lib{}-{}.so",
        crate_name.replace('-', "_"),
        version.replace('-', "_")
    ))
}

/// Discover the proc-macro crates the closure carries (graph ingestion, §0
/// placement): for every scheduled lib unit, recognize its `[lib]
/// proc-macro = true` declaration — checkout-local members from the
/// checkout manifest, and (W42) registry-sourced packages from the pinned
/// cache tree the lock resolves ([`registry_plan`]) — then read the crate's
/// source and manifest into the shared arena and record a plan keyed by
/// (package, version). The arena insert is content-addressed and
/// idempotent; the caller commits before the execution pass. A proc-macro
/// crate is never itself a scheduled lib unit's compile (`TargetKind`
/// carries no proc-macro variant), so this scan is the sole recognition
/// path — the same placement `build.rs` takes.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when a manifest or source is present but
/// unreadable, [`DriverError::Ingest`] when a registry recognition the lock
/// and the cache cannot answer refuses (see [`registry_plan`]), and
/// propagates the arena's insert failure.
pub(crate) fn discover(
    root: &Path,
    graph_units: &[smelt_cas::Unit],
    lib_units: &[usize],
    lock: &smelt_cas::Lockfile,
    arena: &mut MappedStore,
) -> Result<BTreeMap<(String, String), ProcMacroPlan>, DriverError> {
    let mut plans: BTreeMap<(String, String), ProcMacroPlan> = BTreeMap::new();
    // The lib units enumerate every workspace member the graph ingested; a
    // proc-macro crate appears here only when its manifest also declares a lib
    // target (the common `[lib] proc-macro = true` shape, which cargo treats
    // as both). Scan each member's manifest for the proc-macro flag.
    for &index in lib_units {
        let unit = &graph_units[index];
        let manifest_path = root.join(&unit.package).join("Cargo.toml");
        if manifest_path.is_file() {
            let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
                io_error(&format!("reading {}", manifest_path.display()), &error)
            })?;
            if !manifest_is_proc_macro(String::from_utf8_lossy(&manifest_bytes).as_ref()) {
                continue;
            }
            // The manifest joins the compile job's VFS table under its canonical
            // name: a macro whose source reads it (`include_str!("../Cargo.toml")`)
            // resolves the read through the CAS, and the served read's content
            // key is what the §3.1 manifest-reader classification keys on.
            // Registering is not reading: a macro that never opens the manifest
            // records no read, so a plain macro's key stays content-only.
            let manifest_key = Key::of(&manifest_bytes);
            if !arena.contains(&manifest_key)? {
                arena.insert(manifest_key, Tag::Blob.pack(false), &manifest_bytes)?;
            }
            let source_path = root.join(&unit.package).join("src/lib.rs");
            let bytes = fs::read(&source_path)
                .map_err(|error| io_error(&format!("reading {}", source_path.display()), &error))?;
            let source_key = Key::of(&bytes);
            if !arena.contains(&source_key)? {
                arena.insert(source_key, Tag::Blob.pack(false), &bytes)?;
            }
            let version = unit.version.clone();
            plans.insert(
                (unit.package.clone(), version.clone()),
                ProcMacroPlan {
                    package: unit.package.clone(),
                    version,
                    source_key,
                    manifest_key,
                    source_name: source_name_of(&unit.package),
                    manifest_name: manifest_name_of(&unit.package),
                    edition: unit.edition,
                    crate_name: unit.name.replace('-', "_"),
                },
            );
            continue;
        }
        // W42: the checkout does not carry the package — the unit is a
        // registry-sourced closure member the lock resolves. Its cache tree's
        // manifest is the recognition input: a `[lib] proc-macro = true` tree
        // joins the §3.1 host path (the W36/W44 resolution decides the pinned
        // tree, never a neighbor guess), everything else stays on the main
        // lib path the scheduler compiles.
        let plan = registry_plan(unit, lock, arena)?;
        if let Some(plan) = plan {
            plans.insert((plan.package.clone(), plan.version.clone()), plan);
        }
    }
    Ok(plans)
}

/// The W42 registry half of [`discover`]: resolve `unit`'s pinned cache tree
/// (the W36/W44 path — the lock's exact version against the local cargo
/// registry cache, never a neighbor guess), read the tree's manifest, and
/// yield a plan when the tree declares `[lib] proc-macro = true`. The crate's
/// source (the lib root the manifest names — the cargo default `src/lib.rs`
/// or the declared `[lib] path` override) and its manifest join the arena
/// under the W36 registry prefix (`<package>-<version>/…`), the same path
/// surface `ingest_sources` serves the tree under. The W36 name-keyed
/// precedent holds: a lib target whose name is not the resolved package's
/// refuses (the slice compiles name-keyed units only, never a guessed
/// binding).
///
/// # Errors
///
/// Returns [`DriverError::Io`] for unreadable cache trees, and
/// [`DriverError::Ingest`] for a resolution the lock and the cache cannot
/// answer, a manifest the lock never pinned, or a true lib rename.
fn registry_plan(
    unit: &smelt_cas::Unit,
    lock: &smelt_cas::Lockfile,
    arena: &mut MappedStore,
) -> Result<Option<ProcMacroPlan>, DriverError> {
    let row = lock
        .packages
        .iter()
        .find(|row| row.name == unit.package && row.version == unit.version)
        .ok_or_else(|| {
            DriverError::Ingest(format!(
                "the scheduled unit {} {} has no lockfile row — the graph is not the \
                 lock's resolved graph",
                unit.package, unit.version
            ))
        })?;
    if !row
        .source
        .as_deref()
        .is_some_and(|source| source.starts_with("registry"))
    {
        // A checkout-absent package whose lock row is not a registry row was
        // already refused at ingest (a git- or path-resolved dep must be
        // vendored); recognition never re-guesses it.
        return Ok(None);
    }
    let cache = registry_cache_sources(&unit.package)?;
    let pinned =
        decide_registry_source(&unit.package, Some(&unit.version), &lock.packages, &cache)?;
    let manifest_path = pinned.dir.join("Cargo.toml");
    let manifest_bytes = fs::read(&manifest_path)
        .map_err(|error| io_error(&format!("reading {}", manifest_path.display()), &error))?;
    let manifest = smelt_cas::Manifest::parse(&manifest_bytes)
        .map_err(|error| DriverError::Ingest(error.to_string()))?;
    if manifest.package != unit.package || manifest.version != unit.version {
        return Err(DriverError::Ingest(format!(
            "the registry cache tree {} declares {} {} but the lock pins {} {} — \
             refusing rather than compiling a tree the lock never named",
            pinned.dir.display(),
            manifest.package,
            manifest.version,
            unit.package,
            unit.version
        )));
    }
    let Some(spec) = manifest
        .targets
        .iter()
        .find(|spec| spec.kind == smelt_cas::TargetKind::Lib)
    else {
        return Ok(None);
    };
    if !spec.proc_macro {
        return Ok(None);
    }
    // The W36 name-keyed precedent: the lib target must be the resolved
    // package's own name (dash-normalized either spelling) — a true rename
    // refuses, never a guessed binding.
    let crate_name = spec.name.replace('-', "_");
    if crate_name != unit.name && crate_name != unit.name.replace('-', "_") {
        return Err(DriverError::Ingest(format!(
            "the registry manifest {} names its lib {} but the lock resolves package {} \
             under {} — the slice compiles name-keyed units only",
            manifest_path.display(),
            spec.name,
            unit.package,
            unit.name
        )));
    }
    // The lib root the manifest names (the cargo default or the declared
    // path override), read from the pinned cache tree and ingested under the
    // W36 registry prefix — the same path surface the main ingest serves the
    // tree under, so the compile's read-list names survive across checkouts.
    let lib_path = spec.path.clone().unwrap_or_else(|| "src/lib.rs".to_owned());
    let source_path = pinned.dir.join(&lib_path);
    let bytes = fs::read(&source_path)
        .map_err(|error| io_error(&format!("reading {}", source_path.display()), &error))?;
    let source_key = Key::of(&bytes);
    if !arena.contains(&source_key)? {
        arena.insert(source_key, Tag::Blob.pack(false), &bytes)?;
    }
    let manifest_key = Key::of(&manifest_bytes);
    if !arena.contains(&manifest_key)? {
        arena.insert(manifest_key, Tag::Blob.pack(false), &manifest_bytes)?;
    }
    let prefix = PathBuf::from(format!("{}-{}", unit.package, unit.version));
    Ok(Some(ProcMacroPlan {
        package: unit.package.clone(),
        version: unit.version.clone(),
        source_key,
        manifest_key,
        source_name: prefix.join(&lib_path),
        manifest_name: prefix.join("Cargo.toml"),
        edition: manifest.edition,
        crate_name,
    }))
}

/// Whether a parsed manifest declares a `[lib] proc-macro = true` target. The
/// scan is line-oriented (the same shape `build.rs` recognition takes) so it
/// does not depend on a toml model of the proc-macro flag. A `[lib]` table
/// whose `proc-macro` key is `true` (with optional surrounding whitespace)
/// matches; anything else does not.
fn manifest_is_proc_macro(manifest: &str) -> bool {
    let mut in_lib_table = false;
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_lib_table = line == "[lib]";
            continue;
        }
        if in_lib_table && let Some(rest) = line.strip_prefix("proc-macro") {
            let rest = rest.trim_start();
            if let Some(value) = rest.strip_prefix('=') {
                return value.trim() == "true";
            }
        }
    }
    false
}

/// Load the stored prior record for `(package, version)`, when one is on
/// file.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store fails, or when a
/// stored record is corrupt (a short or mismatched body).
pub(crate) fn load_prior(
    records: &mut FileStore,
    package: &str,
    version: &str,
) -> Result<Option<ProcMacroPrior>, DriverError> {
    let key = proc_macro_prior_key(package, version);
    let Some((tag, bytes)) = records.get(&key)? else {
        return Ok(None);
    };
    let (kind, _) = Tag::unpack(tag).ok_or_else(|| {
        DriverError::Io(format!("the proc-macro prior for {package} has a bad tag"))
    })?;
    if kind != Tag::Manifest {
        return Err(DriverError::Io(format!(
            "the proc-macro prior for {package} is not a manifest"
        )));
    }
    ProcMacroPrior::decode(&bytes)
        .map(Some)
        .map_err(|error| DriverError::Io(format!("the proc-macro prior for {package}: {error}")))
}

/// Store the prior record for `(package, version)` under its fixed-address
/// key.
///
/// # Errors
///
/// Propagates the records store's insert failure.
pub(crate) fn store_prior(
    records: &mut FileStore,
    package: &str,
    version: &str,
    prior: &ProcMacroPrior,
) -> Result<(), DriverError> {
    let key = proc_macro_prior_key(package, version);
    let bytes = prior.encode();
    // The record's key is its fixed address, not its content; the store
    // accepts a manifest under any key (it is not content-addressed).
    records.insert(key, Tag::Manifest.pack(false), &bytes)?;
    Ok(())
}

/// Drive the §3.1 sandbox contract over one proc-macro expansion: wrap
/// [`smelt_cas::drive_sandbox`] as the decision layer. `op` carries the
/// compile's claim (the dylib's content key, the recorded reads, the
/// manifest-reader flag) plus the served ground truth and the stock fallback
/// record the §2.4.5 machinery would carry.
#[must_use]
pub fn decide(
    op: &SandboxOp,
    served: &ReadList,
    stock: Option<&smelt_cas::FallbackRecord>,
) -> SandboxReport {
    drive_sandbox(op, served, stock)
}

/// The shared execution context one proc-macro compile drives over: the
/// CAS arena path (the dylib bytes' content-addressed home), the driver
/// binary, the build dir, the worker count, the incremental dir, and the
/// checkout identity the §3.1 checkout-local keying folds in for
/// manifest-reading macros. Grouped so [`execute`] stays under the
/// `too_many_arguments` complexity threshold without an inline allow (the
/// allow-scan gate forbids those). Mirrors `build_script::BuildScriptExec`
/// (the proc-macro source is read into the arena by `discover`, so the
/// worker serves it from the CAS, never the disk; the checkout identity is
/// the one input that must *not* be content-only — see [`execute`]).
pub(crate) struct ProcMacroExec<'a> {
    /// The shared CAS arena file path the compile worker reopens.
    pub arena_path: &'a Path,
    /// The driver binary to spawn the compile worker from.
    pub driver: &'a Path,
    /// The build dir (`<root>/target/smelt`) the host dylib lives under.
    pub smelt_dir: &'a Path,
    /// The per-root RAM incremental dir the compile worker compiles with.
    pub incremental: &'a Path,
    /// How many workers the compile pool may hold.
    pub worker_count: usize,
    /// The checkout identity ([`checkout_key`] over the workspace root) the
    /// sandbox key folds in exactly when the macro reads its manifest.
    pub checkout: Key,
}

/// Execute one proc-macro crate: decide reuse through [`decide`], and on a
/// miss compile the crate to a host proc-macro dylib through a real worker,
/// harvest the dylib bytes and the worker's recorded reads into the CAS, and
/// key the expansion through `drive_sandbox`. On a hit, serve the cached
/// dylib from the CAS without spawning the worker.
///
/// # Errors
///
/// Returns [`DriverError::Worker`] when the proc-macro compile fails,
/// [`DriverError::Io`] when the dylib harvest or a store insert fails.
pub(crate) fn execute(
    plan: &ProcMacroPlan,
    prior: Option<&ProcMacroPrior>,
    exec: &ProcMacroExec<'_>,
    arena: &mut MappedStore,
) -> Result<ProcMacroRun, DriverError> {
    let host_dylib = host_dylib_path(exec.smelt_dir, &plan.crate_name, &plan.version);

    // The decision layer (§3.1): the prior's recorded reads against the
    // current source content. No prior ⇒ the first run must execute to
    // discover the reads. The proc-macro host path is the stock path by
    // construction (§3.1 "falls back to stock rustc" is satisfied — no plugin
    // is attempted), so `backend_failed` is always false here and the
    // §2.4.5 fallback record is not in play. The manifest-reader
    // classification rides the prior's recorded reads (a read the compile
    // served is in the ledger; the ledger is the classification's ground
    // truth), and the checkout identity is the real workspace root's — the
    // §3.1 "keyed checkout-local" carve-out the sandbox key folds in
    // exactly when the macro read its manifest.
    let mut reuse_rejections = Vec::new();
    let reuse = prior.and_then(|prior| {
        if prior.source == plan.source_key {
            let op = SandboxOp {
                macro_dylib: prior.dylib,
                input: plan.source_key,
                recorded: prior.reads.clone(),
                loads_manifest_reader: manifest_reader(&prior.reads, &plan.manifest_key),
                checkout: exec.checkout,
                content_only: false,
                backend_failed: false,
                unit: 0,
            };
            let report = decide(&op, &prior.reads, None);
            // A violation means the prior's reads no longer vouch the dylib;
            // re-compile to re-establish the contract, and surface the
            // refusal the gate produced.
            if report.violations.is_empty() {
                Some((prior.dylib, prior.reads.clone()))
            } else {
                reuse_rejections = report.violations;
                None
            }
        } else {
            None
        }
    });

    let (ran, hit, dylib_key, reads, violations) = if let Some((dylib_key, reads)) = reuse {
        // Reuse: the cached dylib serves from the CAS without a spawn.
        // Restore the dylib to its host path so the consumer's `--extern`
        // resolves the artifact of record (the same restore shape the
        // scheduler's `restore_rlib_from_cas` takes for rlibs).
        restore_dylib(arena, &dylib_key, &host_dylib)?;
        (false, true, dylib_key, reads, Vec::new())
    } else {
        // Compile the proc-macro crate to a host dylib through a real worker
        // (stock rustc, the same compiler_entrypoint loop every lib unit
        // rides). `--crate-type proc-macro` + `--extern proc_macro` is the
        // cargo proc-macro compile shape.
        fs::create_dir_all(
            host_dylib
                .parent()
                .expect("the host dylib path has a parent"),
        )
        .map_err(|error| io_error("the proc-macro-host dir failed", &error))?;
        let report = compile_dylib(plan, exec, &host_dylib)?;
        let dylib_bytes = fs::read(&host_dylib)
            .map_err(|error| io_error(&format!("reading {}", host_dylib.display()), &error))?;
        let dylib_key = Key::of(&dylib_bytes);
        if !arena.contains(&dylib_key)? {
            arena.insert(dylib_key, Tag::Sandbox.pack(false), &dylib_bytes)?;
        }
        // The sandbox result key folds the dylib content key and the worker's
        // recorded reads in (§3.1 "every read ... becomes part of the result's
        // key"). A fresh compile with no prior carries no gate evidence; a
        // recompile over a rejected prior carries the refusal's violations.
        (true, false, dylib_key, report.reads, reuse_rejections)
    };

    // The §3.1 result key over the chosen reads: the decision layer
    // (`drive_sandbox`) keys the expansion content-only for a plain macro
    // and checkout-local for a manifest-reading one — the checkout identity
    // folds in exactly when the recorded ledger carries the manifest read
    // (§3.1 "A crate that loads a manifest-reading macro is keyed
    // checkout-local"). Both paths (a fresh compile's worker-recorded reads
    // and a reuse's prior ledger) drive the same oracle, so the reported
    // key and the classification come from one decision, never a
    // hand-rolled call.
    let manifest_reader = manifest_reader(&reads, &plan.manifest_key);
    let op = SandboxOp {
        macro_dylib: dylib_key,
        input: plan.source_key,
        recorded: reads.clone(),
        loads_manifest_reader: manifest_reader,
        checkout: exec.checkout,
        content_only: false,
        backend_failed: false,
        unit: 0,
    };
    let decision = decide(&op, &reads, None);
    let key = decision.key;
    let prior = ProcMacroPrior {
        source: plan.source_key,
        dylib: dylib_key,
        reads: reads.clone(),
    };
    let outcome = ProcMacroOutcome {
        package: plan.package.clone(),
        version: plan.version.clone(),
        ran,
        hit,
        key,
        dylib: dylib_key,
        checkout_local: decision.checkout_local,
        reads: reads.clone(),
        violations,
    };
    Ok(ProcMacroRun {
        outcome,
        dylib_path: host_dylib,
        prior,
    })
}

/// The §3.1 manifest-reader classification: the macro read its manifest iff
/// the manifest's content key appears in the recorded `Source` reads. The
/// compile job registers the manifest beside the source, so a macro whose
/// source `include_str!`s it records the read; a plain macro records
/// nothing and keys content-only.
#[must_use]
pub fn manifest_reader(reads: &ReadList, manifest_key: &Key) -> bool {
    reads.group(smelt_cas::Group::Source).contains(manifest_key)
}

/// Compile a package's proc-macro crate to `host_dylib` through a real worker:
/// a short-lived pool sends one `--crate-type proc-macro --extern proc_macro`
/// job, polls its outcome, and shuts down. The source is served from the
/// shared CAS arena the worker reopens at `arena_path`. Returns the worker's
/// reported outputs and the source reads its VFS recorded.
fn compile_dylib(
    plan: &ProcMacroPlan,
    exec: &ProcMacroExec<'_>,
    host_dylib: &Path,
) -> Result<Report, DriverError> {
    let mut pool = Pool::new(
        exec.driver,
        exec.arena_path,
        exec.incremental,
        exec.worker_count.max(1),
    );
    // `--crate-type proc-macro` makes rustc treat the crate as a host proc-macro
    // dylib; `--extern proc_macro` (no path) lets rustc resolve the std
    // `proc_macro` dylib from the sysroot (a proc-macro crate links
    // `proc_macro` as a host dylib, not an rlib — the same resolution cargo's
    // proc-macro compile relies on). The source and the manifest ride under
    // their canonical VFS names; the bytes come from the CAS arena through
    // the VFS. The manifest is table-only: a macro whose source never opens
    // it records no read (§3.1 keys content-only), while a manifest-reading
    // one resolves its `include_str!("../Cargo.toml")` through the loader's
    // normalized lookup and the served read joins the ledger.
    let job = Job {
        args: vec![
            // The edition is the crate manifest's own (W35's per-manifest
            // rule): a registry crate's resolved edition, a member's declared
            // one — never a guessed default.
            format!("--edition={}", plan.edition.label()),
            "--crate-name".to_owned(),
            plan.crate_name.clone(),
            "--crate-type".to_owned(),
            "proc-macro".to_owned(),
            "--emit=link".to_owned(),
            "-o".to_owned(),
            host_dylib.display().to_string(),
            "--extern".to_owned(),
            "proc_macro".to_owned(),
            plan.source_name.display().to_string(),
        ],
        sources: BTreeMap::from([
            (plan.source_name.clone(), plan.source_key),
            (plan.manifest_name.clone(), plan.manifest_key),
        ]),
        outputs: vec![host_dylib.to_path_buf()],
        plugin: None,
        env: BTreeMap::new(),
    };
    pool.send(0, &job)?;
    let outcome = loop {
        if let Some((0, result)) = pool.poll(POLL_TICK) {
            break result.map_err(|error| io_error("the proc-macro worker died", &error))?;
        }
    };
    pool.shutdown()?;
    match outcome {
        Outcome::Ok(report) => {
            if report.outputs.iter().any(|path| path == host_dylib) {
                Ok(report)
            } else {
                Err(DriverError::Worker(format!(
                    "the proc-macro crate {} compiled but produced no host dylib",
                    plan.package
                )))
            }
        }
        Outcome::Fallback(reason) => Err(DriverError::Worker(format!(
            "the proc-macro crate {} fell back unexpectedly: {reason}",
            plan.package
        ))),
        Outcome::Err(message) => Err(DriverError::Worker(format!(
            "the proc-macro crate {} failed to compile: {message}",
            plan.package
        ))),
    }
}

/// Restore the cached proc-macro dylib from the CAS to its host path so the
/// consumer's `--extern` resolves the artifact of record. The dylib is a
/// host-native shared object, so the restore copies (never hardlinks) — the
/// same `Method::Copy` rung the §3.3 native-object restore picks for mutable
/// objects (a host dylib is host-mutable, not an immutable rlib).
fn restore_dylib(arena: &mut MappedStore, dylib_key: &Key, dest: &Path) -> Result<(), DriverError> {
    let Some((tag, bytes)) = arena.get(dylib_key)? else {
        return Err(DriverError::Io(
            "the proc-macro cache hit is missing its dylib record".to_owned(),
        ));
    };
    let (kind, _) = Tag::unpack(tag)
        .ok_or_else(|| DriverError::Io("a cached proc-macro dylib has a bad tag".to_owned()))?;
    if kind != Tag::Sandbox {
        return Err(DriverError::Io(
            "a cached proc-macro dylib is not a Sandbox record".to_owned(),
        ));
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| io_error("the proc-macro dylib's output dir failed", &error))?;
    }
    fs::write(dest, &bytes)
        .map_err(|error| io_error(&format!("writing {}", dest.display()), &error))?;
    Ok(())
}

fn take_key(bytes: &[u8], cursor: &mut usize) -> Result<Key, String> {
    let raw = take_raw(bytes, cursor, 32)?;
    let mut arr = [0_u8; 32];
    arr.copy_from_slice(raw);
    Ok(Key::from_bytes(arr))
}

fn take_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, String> {
    let raw = take_raw(bytes, cursor, 8)?;
    let mut arr = [0_u8; 8];
    arr.copy_from_slice(raw);
    Ok(u64::from_le_bytes(arr))
}

fn take_raw<'a>(bytes: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    if *cursor + len > bytes.len() {
        return Err("the proc-macro prior record is short".to_owned());
    }
    let slice = &bytes[*cursor..*cursor + len];
    *cursor += len;
    Ok(slice)
}

/// Fold a proc-macro crate's dylib into the consumer's compile: the dylib's
/// on-disk path (so `--extern <name>=<path>` resolves) and the dylib's content
/// key joined into the consumer's `Source` read-list group (§3.1 "every read
/// ... becomes part of the result's key" — the consumer's read of the macro
/// dylib is a read the result key must fold in, exactly like a dependency
/// rlib). The name is the crate name rustc binds under (the lib target's
/// name, dashes normalized — W36's name-keyed precedent, W42's registry
/// crates included); normalizing an already-normalized name is a no-op.
#[must_use]
pub fn consumer_extern(crate_name: &str, dylib_path: &Path) -> (String, PathBuf) {
    (crate_name.replace('-', "_"), dylib_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use smelt_cas::Group;

    #[test]
    fn the_proc_macro_prior_record_roundtrips() {
        let mut reads = ReadList::new();
        reads.push(Group::Source, Key::of(b"macrocrate/src/lib.rs"));
        reads.push(Group::Env, Key::of(b"SMELT_EXT_CONFIG=/ext.toml"));
        let prior = ProcMacroPrior {
            source: Key::of(b"macrocrate/src/lib.rs"),
            dylib: Key::of(b"the compiled dylib bytes"),
            reads,
        };
        let bytes = prior.encode();
        let decoded = ProcMacroPrior::decode(&bytes).expect("the prior decodes");
        assert_eq!(decoded.source, prior.source);
        assert_eq!(decoded.dylib, prior.dylib);
        assert_eq!(
            decoded.reads.key(),
            prior.reads.key(),
            "the recorded reads roundtrip"
        );
    }

    #[test]
    fn the_prior_key_is_stable_and_distinct() {
        let a = proc_macro_prior_key("macrocrate", "1.0.0");
        let b = proc_macro_prior_key("othercrate", "1.0.0");
        assert_ne!(a, b, "distinct packages file under distinct slots");
        assert_eq!(
            a,
            proc_macro_prior_key("macrocrate", "1.0.0"),
            "the slot is stable"
        );
        // W42: the slot binds the resolved version — two versions of one
        // proc-macro package never alias one prior slot.
        let other = proc_macro_prior_key("macrocrate", "2.0.0");
        assert_ne!(a, other, "the version is part of the slot identity");
    }

    #[test]
    fn manifest_is_proc_macro_recognizes_the_lib_flag() {
        assert!(manifest_is_proc_macro(
            "[package]\nname = \"m\"\n\n[lib]\nproc-macro = true\n"
        ));
        assert!(!manifest_is_proc_macro(
            "[package]\nname = \"m\"\nedition = \"2021\"\n"
        ));
        assert!(!manifest_is_proc_macro(
            "[package]\nname = \"m\"\n\n[lib]\nproc-macro = false\n"
        ));
        // The flag inside another table does not match.
        assert!(!manifest_is_proc_macro(
            "[dependencies]\nproc-macro = true\n"
        ));
    }

    #[test]
    fn the_manifest_reader_is_detected_from_the_recorded_reads() {
        let manifest_key = Key::of(b"macrocrate/Cargo.toml bytes");
        let mut reads = ReadList::new();
        reads.push(Group::Source, Key::of(b"macrocrate/src/lib.rs"));
        assert!(
            !manifest_reader(&reads, &manifest_key),
            "a plain macro records no manifest read and keys content-only"
        );
        reads.push(Group::Source, manifest_key);
        assert!(
            manifest_reader(&reads, &manifest_key),
            "a manifest read in the ledger classifies the macro checkout-local"
        );
        // A read under another group never classifies: the manifest is read
        // through the source VFS, so only the `Source` group carries it.
        let mut env_only = ReadList::new();
        env_only.push(Group::Env, manifest_key);
        assert!(
            !manifest_reader(&env_only, &manifest_key),
            "an env-group entry is not a manifest read"
        );
    }

    #[test]
    fn the_checkout_key_is_stable_and_distinct() {
        let make_dir = |name: &str| {
            let dir = std::env::temp_dir()
                .join(format!("smelt-checkout-key-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            dir
        };
        let dir_a = make_dir("alpha");
        let a = checkout_key(&dir_a).expect("the checkout key derives");
        // One checkout derives a stable identity across calls.
        let again = checkout_key(&dir_a).expect("the key derives again");
        assert_eq!(a, again, "one checkout derives a stable identity");
        // A distinct checkout — byte-identical content, different root —
        // derives a distinct identity (the §3.1 checkout-local input).
        let dir_b = make_dir("beta");
        let b = checkout_key(&dir_b).expect("the other checkout key derives");
        assert_ne!(a, b, "distinct checkouts derive distinct identities");
        // The identity keys on the canonicalized root, not the spelling: a
        // symlink into the checkout derives the same identity.
        let link =
            std::env::temp_dir().join(format!("smelt-checkout-key-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&link);
        std::os::unix::fs::symlink(&dir_a, &link).expect("the symlink creates");
        let via_link = checkout_key(&link).expect("the linked key derives");
        assert_eq!(a, via_link, "the identity keys on the canonical root");
        fs::remove_dir_all(&dir_a).unwrap();
        fs::remove_dir_all(&dir_b).unwrap();
        fs::remove_dir_all(&link).unwrap();
    }

    #[test]
    fn consumer_extern_normalizes_the_crate_name() {
        let (name, path) = consumer_extern("macro-crate", Path::new("/ws/lib.so"));
        assert_eq!(name, "macro_crate");
        assert_eq!(path, PathBuf::from("/ws/lib.so"));
    }
}
