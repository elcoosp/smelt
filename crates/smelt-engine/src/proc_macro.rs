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
//! W47 (§5 Phase P9) joins the W42 residual — a macro crate's OWN registry
//! dependencies (the `serde_derive` shape: `syn`/`quote`/`proc-macro2`) and
//! multi-file macro trees:
//!
//! * the compile job's VFS table carries the crate's FULL source tree (the
//!   W35 surface, `ingest_tree` reused): `mod` resolution, `#[path]`, and
//!   `include_str!` resolve from the CAS; a read outside the tree refuses
//!   the compile honestly, never a disk escape;
//! * the macro crate's own registry dependency closure resolves
//!   recursively through the W36/W44 pinned-cache resolution (`resolve_lock`
//!   over the lock's rows, `decide_registry_source` against the cache,
//!   post-order so a dep's own deps compile first), each member compiles to
//!   a version-suffixed rlib through a real worker (`proc-macro-host/deps/`),
//!   and the macro job carries `--extern <name>=<rlib>` for every closure
//!   member — the join a macro that links its deps cannot compile without;
//! * each dep rlib rides its own prior ledger keyed by its whole input
//!   identity (tree + edition + features + the dep rlibs it linked), so a
//!   warm cycle restores the closure from the CAS without re-spawning, and
//!   a dep edit re-compiles exactly its reach: the rlib, the macro (the
//!   prior's dep identity moved), and the consumer;
//! * the macro's recorded ledger folds the dep rlib keys it linked (§3.1
//!   "every read ... becomes part of the result's key", for the compile
//!   inputs the join added), so the expansion key tracks the closure and a
//!   key that forgets it is refused (the §3.6 oracle, INV-01).
//!
//! Named boundary (deliberately): a checkout-local macro's WORKSPACE-SOURCED
//! dependency refuses loudly — the member is a scheduled-slice unit whose
//! rlib does not exist at pre-pass time, so the engine refuses rather than
//! compile the macro dep-less or guess a binding (the detector's shape);
//! its REGISTRY-sourced deps join through the pre-pass (the named residual
//! the checkout-local macro-dep closure delivery closed).
//!
//! The per-macro closure dedup (the other named residual) is CLOSED here:
//! one [`ClosureLedger`] per pre-pass — a member two macro plans share
//! compiles once per build (the first plan to miss the committed store
//! prior owns the real worker job; the staged records' invisibility would
//! otherwise re-spawn it per macro), every later plan serves from the memo,
//! and a plan whose input identity disagrees with the memo refuses loudly.
//!
//! The pre-pass multi-version disambiguation (the third named residual) is
//! CLOSED here: every member job carries the W41 `-C metadata`
//! disambiguator ([`macro_dep_disambiguator`] — the same `smelt unit
//! metadata 1` derivation the main path's collided units ride, folded into
//! [`macro_dep_input_key`] so a warm cycle can never restore an
//! un-disambiguated rlib), and the macro job's `--extern` set binds the
//! plan's DIRECT dependency rows explicitly, a transitive member only when
//! its crate name nothing bound — a closure carrying two versions of one
//! package binds one pair per name (the duplicate binding rustc refuses
//! E0464), the other version serving the metadata walk through `-L`. The
//! ingest's workspace facts key (package, version) end to end (the W41
//! shape through `smelt_cas`'s `Graph::ingest`), so the two-version closure
//! resolves its manifests and features per version, never name-merged.
//!
//! INV-07: every noun here is a real external interface — a spawned worker
//! compiling a real proc-macro crate, a real `--extern` the consumer session
//! binds — never a simulation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use smelt_cas::{
    Edition, FileStore, Group, Key, MappedStore, ReadList, SandboxOp, SandboxReport, Store, Tag,
    TargetKind, drive_sandbox,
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
    /// W47: the crate's FULL source tree under its canonical names (the W35
    /// surface, `ingest_tree` reused) — every file the compile may read, the
    /// lib root and the manifest included, sorted, so `mod` resolution and
    /// `include_str!` serve from the CAS. The compile job's VFS table is
    /// this map.
    pub tree: Vec<(PathBuf, Key)>,
    /// W47: the resolved feature set the graph's unit carries for this
    /// package (the W40 closure fixpoint) — the `--cfg feature="…"` args the
    /// compile rides.
    pub features: BTreeSet<String>,
    /// W47: the macro crate's own registry dependency closure, resolved
    /// recursively through the W36/W44 pinned-cache resolution (the lock's
    /// rows against the local cache), topo-ordered (a dep's own deps before
    /// it). Empty for a zero-dependency macro (the W42 shape). A
    /// checkout-local macro resolves its own closure too (the named
    /// residual, closed for registry-sourced deps): the W40-resolved unit
    /// edges name the members; a workspace-sourced dep refuses honestly
    /// (the member is a scheduled-slice unit whose rlib does not exist at
    /// pre-pass time).
    pub deps: Vec<MacroDepPlan>,
    /// The macro's DIRECT dependency rows — the (package, version) pairs
    /// the macro's own manifest declares (the lock rows the declaring specs
    /// pin), distinguished from the transitive closure members the closure
    /// resolution added. The macro job's `--extern` set binds the direct
    /// rows explicitly (the names the macro's source can spell) and a
    /// transitive member only when its crate name no direct row already
    /// bound — a closure carrying two versions of one package must bind
    /// the DIRECT version's pair, never one `--extern` pair per member of
    /// a twice-carried name (rustc refuses the duplicate binding E0464 at
    /// the first use).
    pub direct: Vec<(String, String)>,
}

/// W47: one registry-sourced crate in a proc-macro crate's own dependency
/// closure, resolved through the W36/W44 pinned-cache resolution (the
/// lock's exact row against the local cargo registry cache, recursively
/// through the dep's own rows). The closure compiles post-order — a dep's
/// own deps before it — and each member's rlib binds its consumers'
/// `--extern` maps.
#[derive(Clone, Debug)]
pub struct MacroDepPlan {
    /// The package the dep crate belongs to.
    pub package: String,
    /// The version the lock resolves the package under (the W41/W42 keying:
    /// two versions of one package never alias — the slot, the rlib path,
    /// and the plans map bind the resolved version).
    pub version: String,
    /// The crate name rustc compiles the dep under (the lib target's name,
    /// dashes normalized — the W36 name-keyed precedent; a true rename
    /// refuses at resolution).
    pub crate_name: String,
    /// The edition the resolved cache tree's manifest declares (the W35
    /// per-manifest rule — never a guessed default).
    pub edition: Edition,
    /// The lib root's content key: the compile job's argv input.
    pub source_key: Key,
    /// The lib root's canonical VFS name (`<package>-<version>/…`).
    pub source_name: PathBuf,
    /// The manifest's content key (registered beside the tree, so a
    /// manifest-reading dep resolves the read through the CAS).
    pub manifest_key: Key,
    /// The full source tree under canonical names (the W35 surface), the
    /// manifest included, sorted.
    pub tree: Vec<(PathBuf, Key)>,
    /// The resolved feature set the graph's unit carries (the W40 closure
    /// fixpoint) — the cfgs the compile rides.
    pub features: BTreeSet<String>,
    /// The dep's own lock-row dependencies, resolved to (package, version)
    /// — the edges the compile job's `--extern` set binds and the topo
    /// order follows.
    pub deps: Vec<(String, String)>,
}

/// The stored prior run for one proc-macro crate (§3.1 "key by content +
/// recorded reads"): the source content key, the compiled host dylib's
/// content key, the W47 tree identity (the fold over the crate's full
/// source tree, so a multi-file tree's any-file edit moves it) and dep
/// closure identity (the rlib keys the macro linked, in dependency order —
/// so a dep edit moves it), and the reads the worker's VFS recorded. The
/// dylib bytes themselves live in the CAS under their sandbox result key
/// ([`Tag::Sandbox`]); this record is the ledger that points at them and
/// carries the read-list the next build's reuse decision re-opens.
#[derive(Clone, Debug)]
pub struct ProcMacroPrior {
    /// The `src/lib.rs` content key the last run compiled (the compile
    /// argv's input).
    pub source: Key,
    /// The compiled host proc-macro dylib's content key.
    pub dylib: Key,
    /// W47: the tree identity the last run compiled — the fold over the
    /// crate's full source tree (sorted canonical names × content keys),
    /// the lib root and manifest included. A pre-W47 record carries the
    /// unset marker (the empty `smelt macro tree 0` domain), which never
    /// matches a live tree and honestly re-compiles once.
    pub tree: Key,
    /// W47: the dep closure's rlib content keys the dylib linked, in
    /// dependency (topo) order. A pre-W47 record carries none; the gate
    /// compares this list against the freshly compiled closure.
    pub deps: Vec<Key>,
    /// The reads the worker's VFS recorded for the compile: every source the
    /// session opened, grouped the way `smelt why` diffs them. The sandbox
    /// result key folds this list in (§3.1). W47: the dep rlib keys the
    /// macro linked ride here too (the compile inputs the join added).
    pub reads: ReadList,
}

/// The marker a pre-W47 prior record carries in its tree slot: a fixed
/// domain key over no input, which no live tree fold can produce.
fn tree_unset() -> Key {
    Key::domain("smelt macro tree 0", &[])
}

impl ProcMacroPrior {
    /// Encode the prior record for the records store: the source key, the
    /// dylib content key, the W47 tree fold, the W47 dep closure keys, then
    /// the recorded read-list (each length-prefixed, so a short body is
    /// detected on decode).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(self.source.as_bytes());
        out.extend_from_slice(self.dylib.as_bytes());
        out.extend_from_slice(self.tree.as_bytes());
        out.extend_from_slice(
            &u64::try_from(self.deps.len())
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        for key in &self.deps {
            out.extend_from_slice(key.as_bytes());
        }
        let reads = self.reads.encode();
        out.extend_from_slice(&u64::try_from(reads.len()).unwrap_or(u64::MAX).to_le_bytes());
        out.extend_from_slice(&reads);
        out
    }

    /// Decode a prior record. The W47 shape (tree + deps + reads) is tried
    /// first; a body that exactly fits the pre-W47 shape (source, dylib,
    /// reads) decodes with the unset tree marker and no dep keys — the
    /// reuse gate then honestly re-compiles once against the live
    /// identities.
    ///
    /// # Errors
    ///
    /// Returns a string when neither shape fits or the embedded read-list is
    /// corrupt.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if let Ok(prior) = Self::decode_w47(bytes) {
            return Ok(prior);
        }
        let mut cursor = 0;
        let source = take_key(bytes, &mut cursor)?;
        let dylib = take_key(bytes, &mut cursor)?;
        let len = usize::try_from(take_u64(bytes, &mut cursor)?)
            .map_err(|_| "the proc-macro read-list length overflowed".to_owned())?;
        let reads_bytes = take_raw(bytes, &mut cursor, len)?;
        let reads = ReadList::decode(reads_bytes).map_err(|error| error.to_string())?;
        if cursor != bytes.len() {
            return Err("the proc-macro prior record is long".to_owned());
        }
        Ok(Self {
            source,
            dylib,
            tree: tree_unset(),
            deps: Vec::new(),
            reads,
        })
    }

    /// The W47-shape parse: exact, so a legacy body never decodes as a
    /// plausible-but-wrong W47 record.
    fn decode_w47(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = 0;
        let source = take_key(bytes, &mut cursor)?;
        let dylib = take_key(bytes, &mut cursor)?;
        let tree = take_key(bytes, &mut cursor)?;
        let count = usize::try_from(take_u64(bytes, &mut cursor)?)
            .map_err(|_| "the proc-macro dep count overflowed".to_owned())?;
        // No pre-allocation from the untrusted count: a legacy body's bytes
        // masquerade as a huge dep list, and the bound-checks below — not a
        // `with_capacity` — are what refuse them.
        let mut deps = Vec::new();
        for _ in 0..count {
            deps.push(take_key(bytes, &mut cursor)?);
        }
        let len = usize::try_from(take_u64(bytes, &mut cursor)?)
            .map_err(|_| "the proc-macro read-list length overflowed".to_owned())?;
        let reads_bytes = take_raw(bytes, &mut cursor, len)?;
        let reads = ReadList::decode(reads_bytes).map_err(|error| error.to_string())?;
        if cursor != bytes.len() {
            return Err("the proc-macro prior record is long".to_owned());
        }
        Ok(Self {
            source,
            dylib,
            tree,
            deps,
            reads,
        })
    }
}

/// W47: the stored prior run for one dep-closure member — the input
/// identity the rlib compiled from ([`macro_dep_input_key`]), the compiled
/// rlib's content key, and the reads the worker's VFS recorded. The rlib
/// bytes live in the CAS under their [`Tag::Sandbox`] key; this ledger is
/// what the next build's reuse decision re-opens.
#[derive(Clone, Debug)]
pub struct MacroDepPrior {
    /// The input identity the last run compiled from.
    pub source: Key,
    /// The compiled rlib's content key.
    pub rlib: Key,
    /// The reads the worker's VFS recorded for the compile.
    pub reads: ReadList,
}

impl MacroDepPrior {
    /// Encode the prior record: the input key, the rlib content key, then
    /// the recorded read-list (length-prefixed).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(self.source.as_bytes());
        out.extend_from_slice(self.rlib.as_bytes());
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
        let rlib = take_key(bytes, &mut cursor)?;
        let len = usize::try_from(take_u64(bytes, &mut cursor)?)
            .map_err(|_| "the macro dep read-list length overflowed".to_owned())?;
        let reads_bytes = take_raw(bytes, &mut cursor, len)?;
        let reads = ReadList::decode(reads_bytes).map_err(|error| error.to_string())?;
        if cursor != bytes.len() {
            return Err("the macro dep prior record is long".to_owned());
        }
        Ok(Self {
            source,
            rlib,
            reads,
        })
    }
}

/// W47: the fixed-address key the dep-closure member's prior record lives
/// under, keyed (package, version) — two versions of one package never
/// alias one prior slot (the W41/W42 keying precedent).
#[must_use]
pub fn macro_dep_prior_key(package: &str, version: &str) -> Key {
    Key::domain(
        "smelt macrodep prior 1",
        &[package.as_bytes(), version.as_bytes()],
    )
}

/// W47: the input identity one dep-closure member's rlib compiles from —
/// the resolved (package, version), the edition, the resolved features,
/// the full source tree (sorted canonical names × content keys), the dep
/// rlib keys its own compile links, and the disambiguator its argv rides
/// ([`macro_dep_disambiguator`] — a compile-affecting input the artifact
/// identity depends on, so a warm cycle can never restore an
/// un-disambiguated rlib over a disambiguated argv). The reuse gate
/// compares exactly this identity: any moved input (a tree byte, a
/// feature, a dep edit) re-compiles the member.
#[must_use]
pub fn macro_dep_input_key(dep: &MacroDepPlan, extern_keys: &[Key]) -> Key {
    let mut feed = Vec::new();
    feed.extend_from_slice(dep.package.as_bytes());
    feed.push(0);
    feed.extend_from_slice(dep.version.as_bytes());
    feed.push(0);
    feed.push(dep.edition.code());
    for feature in &dep.features {
        feed.extend_from_slice(feature.as_bytes());
        feed.push(0);
    }
    for (name, key) in &dep.tree {
        feed.extend_from_slice(name.as_os_str().as_encoded_bytes());
        feed.push(0);
        feed.extend_from_slice(key.as_bytes());
    }
    for key in extern_keys {
        feed.extend_from_slice(key.as_bytes());
    }
    feed.extend_from_slice(macro_dep_disambiguator(dep).as_bytes());
    Key::domain("smelt macrodep input 1", &[&feed])
}

/// The pre-pass member job's `-C metadata` disambiguator (the W41 rule
/// extended into the pre-pass — the named residual): a stable per-member
/// hash over (package, version, features), the exact derivation the MAIN
/// path's [`pool.rs::unit_disambiguators_of`] spells for collided units
/// (the `smelt unit metadata 1` domain). Every member job carries it: a
/// closure may carry two versions of one package, and the macro session
/// that loads BOTH (its own `--extern` binding to one version, a closure
/// member's metadata walk to the other) hard-errors on colliding
/// `StableCrateId` values when neither compile carried a distinct
/// `-C metadata` — the rlibs' file names never alias (the version-suffixed
/// paths) but their `StableCrateIds` did.
#[must_use]
pub fn macro_dep_disambiguator(dep: &MacroDepPlan) -> String {
    let features = dep
        .features
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\u{1f}");
    let hash = Key::domain(
        "smelt unit metadata 1",
        &[
            dep.package.as_bytes(),
            dep.version.as_bytes(),
            features.as_bytes(),
        ],
    );
    // The first four digest bytes spell the hex — the same shape the main
    // path's unit disambiguator writes.
    let digest = hash.as_bytes();
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// W47: the tree identity a macro prior carries — the fold over the
/// crate's full source tree, sorted canonical names × content keys, the
/// lib root and manifest included. Any file's edit moves it (the W35
/// multi-file surface made every file a compile input; the W42 gate keyed
/// the lib root alone, which a submodule edit slips past).
#[must_use]
pub fn tree_fold(tree: &[(PathBuf, Key)]) -> Key {
    let mut feed = Vec::new();
    for (name, key) in tree {
        feed.extend_from_slice(name.as_os_str().as_encoded_bytes());
        feed.push(0);
        feed.extend_from_slice(key.as_bytes());
    }
    Key::domain("smelt macro tree 1", &[&feed])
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
    /// The per-member run evidence the macro's own dependency-closure
    /// compile produced, in the plan's topo order (the W47 closure order).
    /// One row per [`MacroDepPlan`] member: `ran` marks a member this
    /// pre-pass compiled fresh through a real worker, `hit` marks a member
    /// served without a spawn (the in-build ledger's memo or the stored
    /// prior's restore). Exactly one of the two is `true`.
    pub closure: Vec<ClosureMemberRun>,
}

/// One dep-closure member's answer in a [`ProcMacroOutcome`] (the W47
/// closure's per-member evidence, surfaced for the per-macro closure dedup
/// — the plan's named residual whose acceptance counts the real worker
/// jobs a shared member costs across the whole pre-pass).
#[derive(Clone, Debug)]
pub struct ClosureMemberRun {
    /// The package the member belongs to (the W41/W42 keying: two versions
    /// of one package are two members, never one).
    pub package: String,
    /// The version the lock resolves the member under.
    pub version: String,
    /// Whether this pre-pass compiled the member fresh through a real
    /// worker job.
    pub ran: bool,
    /// Whether the member served without a spawn (the in-build ledger's
    /// memo across the pre-pass's macro plans, or the stored prior's
    /// restore).
    pub hit: bool,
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
    /// W48: the macro's own dep-closure members as the consumer fold
    /// receives them — (crate name, rlib path, rlib key) for every member
    /// the pre-pass compiled. The pool propagates these into each
    /// consumer's compile (`--extern` pairs + the closure's `-L` search
    /// dir), so the consumer's rustc resolves the crates the expansion (or
    /// the members' metadata, the re-export shape) names — not just the
    /// direct edges.
    pub closure: Vec<(String, PathBuf, Key)>,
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
/// name follows rustc's `lib<name>.<dylib suffix>` convention (the
/// `-`→`_`-normalized crate name), so a consumer's
/// `--extern macrocrate=<path>` resolves: rustc rejects a `--extern` whose
/// target lacks the `lib*` prefix, and classifies the file by its platform
/// suffix. The resolved version rides the name (W42): a closure carrying two
/// versions of one proc-macro package compiles two dylibs, and their paths
/// must never alias.
#[must_use]
fn host_dylib_path(smelt_dir: &Path, crate_name: &str, version: &str) -> PathBuf {
    smelt_dir.join("proc-macro-host").join(format!(
        "lib{}-{}{}",
        crate_name.replace('-', "_"),
        version.replace('-', "_"),
        std::env::consts::DLL_SUFFIX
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
            let manifest = smelt_cas::Manifest::parse(&manifest_bytes)
                .map_err(|error| DriverError::Ingest(error.to_string()))?;
            let Some(spec) = manifest
                .targets
                .iter()
                .find(|spec| spec.kind == smelt_cas::TargetKind::Lib)
            else {
                continue;
            };
            if !spec.proc_macro {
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
            // W47: the crate's FULL source tree joins the compile job's table
            // (the W35 surface, `ingest_tree` reused) — `mod` resolution and
            // `include_str!` serve from the CAS, and any file's edit moves the
            // tree identity the reuse gate keys.
            let lib_path = spec.path.clone().unwrap_or_else(|| "src/lib.rs".to_owned());
            let tree = crate::pool::ingest_tree(
                arena,
                &crate::pool::SourceRoot {
                    dir: root.join(&unit.package),
                    prefix: PathBuf::from(&unit.package),
                    root_path: lib_path.clone(),
                    kind: TargetKind::Lib,
                    skip: Vec::new(),
                    crate_name: unit.name.replace('-', "_"),
                    edition: unit.edition,
                },
                &[],
            )?;
            let source_path = root.join(&unit.package).join(&lib_path);
            let bytes = fs::read(&source_path)
                .map_err(|error| io_error(&format!("reading {}", source_path.display()), &error))?;
            let source_key = Key::of(&bytes);
            if !arena.contains(&source_key)? {
                arena.insert(source_key, Tag::Blob.pack(false), &bytes)?;
            }
            let mut tree = tree;
            tree.push((manifest_name_of(&unit.package), manifest_key));
            tree.sort();
            tree.dedup();
            let features = graph_units
                .iter()
                .find(|candidate| {
                    candidate.package == unit.package
                        && candidate.version == unit.version
                        && candidate.kind == TargetKind::Lib
                })
                .map(|candidate| candidate.features.clone())
                .unwrap_or_default();
            // The named residual, closed for registry-sourced deps: the
            // checkout-local macro's own dependency closure resolves through
            // the same W47 machinery the registry macro half rides (see
            // [`checkout_local_deps`]). A workspace-sourced dep refuses
            // honestly — never a guessed binding.
            let version = unit.version.clone();
            let deps = checkout_local_deps(root, unit, lock, graph_units, arena)?;
            let direct = unit
                .deps
                .iter()
                .map(|dep_index| {
                    let dep_unit = &graph_units[*dep_index];
                    (dep_unit.package.clone(), dep_unit.version.clone())
                })
                .collect();
            plans.insert(
                (unit.package.clone(), version.clone()),
                ProcMacroPlan {
                    package: unit.package.clone(),
                    version,
                    source_key,
                    manifest_key,
                    source_name: PathBuf::from(&unit.package).join(&lib_path),
                    manifest_name: manifest_name_of(&unit.package),
                    edition: unit.edition,
                    crate_name: unit.name.replace('-', "_"),
                    tree,
                    features,
                    deps,
                    direct,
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
        let plan = registry_plan(unit, lock, graph_units, arena)?;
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
/// Read one pinned cache tree's manifest and validate it against the lock's
/// pin: a mis-extracted or renamed tree never compiles under a guessed name.
fn pinned_manifest(
    dir: &Path,
    package: &str,
    version: &str,
) -> Result<(smelt_cas::Manifest, Vec<u8>), DriverError> {
    let manifest_path = dir.join("Cargo.toml");
    let manifest_bytes = fs::read(&manifest_path)
        .map_err(|error| io_error(&format!("reading {}", manifest_path.display()), &error))?;
    let manifest = smelt_cas::Manifest::parse(&manifest_bytes)
        .map_err(|error| DriverError::Ingest(error.to_string()))?;
    if manifest.package != package || manifest.version != version {
        return Err(DriverError::Ingest(format!(
            "the registry cache tree {} declares {} {} but the lock pins {package}              {version} — refusing rather than compiling a tree the lock never named",
            dir.display(),
            manifest.package,
            manifest.version
        )));
    }
    Ok((manifest, manifest_bytes))
}

/// The resolved feature set the graph's unit carries for `(package,
/// version)` (the W40 closure fixpoint) — the cfgs a compile rides.
fn features_of(graph_units: &[smelt_cas::Unit], package: &str, version: &str) -> BTreeSet<String> {
    graph_units
        .iter()
        .find(|candidate| {
            candidate.package == package
                && candidate.version == version
                && candidate.kind == TargetKind::Lib
        })
        .map(|candidate| candidate.features.clone())
        .unwrap_or_default()
}

/// Ingest one registry cache tree's FULL source surface (the W35 walk over
/// the pinned tree) plus its manifest, under the `<package>-<version>`
/// canonical prefix — the shared body of the macro plan's recognition and
/// the dep closure's per-member resolution. Returns the manifest key and the
/// sorted tree table the compile job's VFS serves.
fn ingest_registry_surface(
    arena: &mut MappedStore,
    dir: &Path,
    prefix: &Path,
    lib_path: &str,
    crate_name: &str,
    edition: Edition,
    manifest_bytes: &[u8],
) -> Result<(Key, Vec<(PathBuf, Key)>), DriverError> {
    let mut tree = crate::pool::ingest_tree(
        arena,
        &crate::pool::SourceRoot {
            dir: dir.to_path_buf(),
            prefix: prefix.to_path_buf(),
            root_path: lib_path.to_owned(),
            kind: TargetKind::Lib,
            skip: Vec::new(),
            crate_name: crate_name.to_owned(),
            edition,
        },
        &[],
    )?;
    let manifest_key = Key::of(manifest_bytes);
    if !arena.contains(&manifest_key)? {
        arena.insert(manifest_key, Tag::Blob.pack(false), manifest_bytes)?;
    }
    tree.push((prefix.join("Cargo.toml"), manifest_key));
    tree.sort();
    tree.dedup();
    Ok((manifest_key, tree))
}

/// Read one registry crate's lib root (the manifest's declared path or the
/// cargo default) into the arena under its content key.
fn read_lib_root(arena: &mut MappedStore, dir: &Path, lib_path: &str) -> Result<Key, DriverError> {
    let source_path = dir.join(lib_path);
    let bytes = fs::read(&source_path)
        .map_err(|error| io_error(&format!("reading {}", source_path.display()), &error))?;
    let source_key = Key::of(&bytes);
    if !arena.contains(&source_key)? {
        arena.insert(source_key, Tag::Blob.pack(false), &bytes)?;
    }
    Ok(source_key)
}

fn registry_plan(
    unit: &smelt_cas::Unit,
    lock: &smelt_cas::Lockfile,
    graph_units: &[smelt_cas::Unit],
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
    let (manifest, manifest_bytes) = pinned_manifest(&pinned.dir, &unit.package, &unit.version)?;
    let manifest_path = pinned.dir.join("Cargo.toml");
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
    let source_key = read_lib_root(arena, &pinned.dir, &lib_path)?;
    // W47: the crate's FULL source tree joins the compile job's table (the
    // W35 surface, `ingest_tree` reused) — a multi-file macro tree (the
    // serde_derive shape) resolves its `mod` declarations from the CAS.
    let prefix = PathBuf::from(format!("{}-{}", unit.package, unit.version));
    let (manifest_key, tree) = ingest_registry_surface(
        arena,
        &pinned.dir,
        &prefix,
        &lib_path,
        &crate_name,
        manifest.edition,
        &manifest_bytes,
    )?;
    let features = features_of(graph_units, &unit.package, &unit.version);
    // W47: the macro crate's own registry dependency closure resolves
    // recursively through the W36/W44 pinned-cache resolution — post-order,
    // so a dep's own deps resolve before it and the compile order is ready.
    // The closure starts from the macro's OWN dependency rows: the macro
    // crate itself compiles through the W34/W42 dylib job, never as a
    // closure member (a proc-macro crate-type lib compile would refuse the
    // `#[proc_macro]` attributes).
    let mut closure = DepClosure {
        lock,
        graph_units,
        arena,
        plans: BTreeMap::new(),
        visiting: BTreeSet::new(),
        order: Vec::new(),
    };
    for dep in &row.dependencies {
        let index = smelt_cas::resolve_lock(lock, dep)
            .map_err(|error| DriverError::Ingest(error.to_string()))?;
        let dep_row = &lock.packages[index];
        closure.resolve(&dep_row.name, &dep_row.version)?;
    }
    let deps = closure
        .order
        .iter()
        .map(|key| closure.plans.remove(key).expect("the plan resolved"))
        .collect();
    // The macro's DIRECT dependency rows: the declaring specs' resolved
    // (package, version) pairs — the macro job's `--extern` set binds
    // these explicitly (the W41 keying: a closure carrying two versions
    // of one name binds the direct row's version, never both).
    let mut direct = Vec::with_capacity(row.dependencies.len());
    for dep in &row.dependencies {
        let index = smelt_cas::resolve_lock(lock, dep)
            .map_err(|error| DriverError::Ingest(error.to_string()))?;
        let dep_row = &lock.packages[index];
        let key = (dep_row.name.clone(), dep_row.version.clone());
        if !direct.contains(&key) {
            direct.push(key);
        }
    }
    Ok(Some(ProcMacroPlan {
        package: unit.package.clone(),
        version: unit.version.clone(),
        source_key,
        manifest_key,
        source_name: prefix.join(&lib_path),
        manifest_name: prefix.join("Cargo.toml"),
        edition: manifest.edition,
        crate_name,
        tree,
        features,
        deps,
        direct,
    }))
}

/// Resolve the checkout-local macro's own dependency closure (the named
/// residual, closed for registry-sourced deps): the W40-resolved unit edges
/// name the members, each member resolves through the W36/W44 pinned-cache
/// resolution ([`DepClosure`] — the lock's exact row, never a neighbor
/// guess), and the closure compiles post-order in the pre-pass (its rlibs
/// join the macro job's `--extern` + `-L`). A workspace-sourced dep refuses
/// honestly: the member rides the scheduled slice and its rlib does not
/// exist at pre-pass time — never a guessed binding.
///
/// # Errors
///
/// Returns [`DriverError::Ingest`] when a member the checkout itself
/// carries (the workspace-sourced shape) refuses, and propagates the
/// closure's resolution refusals.
fn checkout_local_deps(
    root: &Path,
    unit: &smelt_cas::Unit,
    lock: &smelt_cas::Lockfile,
    graph_units: &[smelt_cas::Unit],
    arena: &mut MappedStore,
) -> Result<Vec<MacroDepPlan>, DriverError> {
    let mut closure = DepClosure {
        lock,
        graph_units,
        arena,
        plans: BTreeMap::new(),
        visiting: BTreeSet::new(),
        order: Vec::new(),
    };
    for &dep_index in &unit.deps {
        let dep_unit = &graph_units[dep_index];
        if root.join(&dep_unit.package).join("Cargo.toml").is_file() {
            return Err(DriverError::Ingest(format!(
                "the checkout-local proc-macro {} {} declares the workspace-sourced \
                 dependency {} {} — the member rides the scheduled slice and its \
                 rlib does not exist at pre-pass time, so the pre-pass refuses \
                 rather than compile the macro dep-less (the named boundary)",
                unit.package, unit.version, dep_unit.package, dep_unit.version
            )));
        }
        closure.resolve(&dep_unit.package, &dep_unit.version)?;
    }
    Ok(closure
        .order
        .iter()
        .map(|key| closure.plans.remove(key).expect("the plan resolved"))
        .collect())
}

/// W47: the recursive resolver for a proc-macro crate's own registry
/// dependency closure. Every member resolves through the W36/W44 pinned
/// cache (the lock's exact row against the local cargo registry cache,
/// never a neighbor guess), post-order (a dep's own deps before it), keyed
/// (package, version) end to end. Refusals are the honest boundaries: a
/// non-registry dep row (git/path — vendor it), a cache tree the lock
/// never named, a true lib rename, a lib-less dep, and a cycle.
struct DepClosure<'a> {
    lock: &'a smelt_cas::Lockfile,
    graph_units: &'a [smelt_cas::Unit],
    arena: &'a mut MappedStore,
    plans: BTreeMap<(String, String), MacroDepPlan>,
    visiting: BTreeSet<(String, String)>,
    order: Vec<(String, String)>,
}

impl DepClosure<'_> {
    /// Post-order: each direct dep row resolves (and its own closure with
    /// it) before the caller's member — the compile order the rlib jobs
    /// ride, deduplicated per (package, version).
    fn resolve_direct_deps(
        &mut self,
        package: &str,
        version: &str,
    ) -> Result<Vec<(String, String)>, DriverError> {
        let row = self
            .lock
            .packages
            .iter()
            .find(|row| row.name == package && row.version == version)
            .ok_or_else(|| {
                DriverError::Ingest(format!(
                    "the macro crate's dependency {package} {version} has no lockfile \
                     row — the closure resolves the lock's rows, never a guess"
                ))
            })?;
        let mut deps_resolved: Vec<(String, String)> = Vec::new();
        for dep in &row.dependencies {
            let index = smelt_cas::resolve_lock(self.lock, dep)
                .map_err(|error| DriverError::Ingest(error.to_string()))?;
            let dep_row = &self.lock.packages[index];
            self.resolve(&dep_row.name, &dep_row.version)?;
            let dep_key = (dep_row.name.clone(), dep_row.version.clone());
            if !deps_resolved.contains(&dep_key) {
                deps_resolved.push(dep_key);
            }
        }
        Ok(deps_resolved)
    }

    fn resolve(&mut self, package: &str, version: &str) -> Result<(), DriverError> {
        let key = (package.to_owned(), version.to_owned());
        if self.plans.contains_key(&key) {
            return Ok(());
        }
        if !self.visiting.insert(key.clone()) {
            return Err(DriverError::Ingest(format!(
                "the macro crate's registry dependency closure is cyclic at {package} \
                 {version} — a resolved lock cannot cycle, so this is a lock the \
                 engine must refuse"
            )));
        }
        let row = self
            .lock
            .packages
            .iter()
            .find(|row| row.name == package && row.version == version)
            .ok_or_else(|| {
                DriverError::Ingest(format!(
                    "the macro crate's dependency {package} {version} has no lockfile \
                     row — the closure resolves the lock's rows, never a guess"
                ))
            })?;
        if !row
            .source
            .as_deref()
            .is_some_and(|source| source.starts_with("registry"))
        {
            return Err(DriverError::Ingest(format!(
                "the macro crate's dependency {package} {version} resolves to a {} \
                 source — a macro's own registry dependencies join through the \
                 registry half; a git- or path-resolved macro dep must be vendored \
                 into the closure (the named boundary, not this order)",
                row.source.as_deref().unwrap_or("path")
            )));
        }
        let deps_resolved = self.resolve_direct_deps(package, version)?;
        let cache = registry_cache_sources(package)?;
        let pinned = decide_registry_source(package, Some(version), &self.lock.packages, &cache)?;
        let (manifest, manifest_bytes) = pinned_manifest(&pinned.dir, package, version)?;
        let manifest_path = pinned.dir.join("Cargo.toml");
        let Some(spec) = manifest
            .targets
            .iter()
            .find(|spec| spec.kind == smelt_cas::TargetKind::Lib)
        else {
            return Err(DriverError::Ingest(format!(
                "the macro crate's dependency {package} {version} carries no lib \
                 target — the closure compiles lib rlibs only"
            )));
        };
        let crate_name = spec.name.replace('-', "_");
        if crate_name != package && crate_name != package.replace('-', "_") {
            return Err(DriverError::Ingest(format!(
                "the registry manifest {} names its lib {} but the lock resolves \
                 package {package} under {version} — the closure compiles \
                 name-keyed units only (the W36 precedent)",
                manifest_path.display(),
                spec.name
            )));
        }
        let lib_path = spec.path.clone().unwrap_or_else(|| "src/lib.rs".to_owned());
        let prefix = PathBuf::from(format!("{package}-{version}"));
        let source_key = read_lib_root(self.arena, &pinned.dir, &lib_path)?;
        let (manifest_key, tree) = ingest_registry_surface(
            self.arena,
            &pinned.dir,
            &prefix,
            &lib_path,
            &crate_name,
            manifest.edition,
            &manifest_bytes,
        )?;
        let features = features_of(self.graph_units, package, version);
        self.visiting.remove(&key);
        self.order.push(key.clone());
        self.plans.insert(
            key,
            MacroDepPlan {
                package: package.to_owned(),
                version: version.to_owned(),
                crate_name,
                edition: manifest.edition,
                source_key,
                source_name: prefix.join(&lib_path),
                manifest_key,
                tree,
                features,
                deps: deps_resolved,
            },
        );
        Ok(())
    }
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
    /// §3.1 checkout-local keying folds in for manifest-reading macros.
    pub checkout: Key,
    /// W47: the records store the dep closure's prior ledger rides — the
    /// reuse decision and the fresh records live beside the macro's own
    /// prior.
    pub records: &'a mut FileStore,
}

/// Execute one proc-macro crate: decide reuse through [`decide`], and on a
/// miss compile the crate to a host proc-macro dylib through a real worker,
/// harvest the dylib bytes and the worker's recorded reads into the CAS, and
/// key the expansion through `drive_sandbox`. On a hit, serve the cached
/// dylib from the CAS without spawning the worker. The build's shared
/// [`ClosureLedger`] dedups the macro's own dep closure across the
/// pre-pass's macro plans (one compile per (package, version) per build).
///
/// # Errors
///
/// Returns [`DriverError::Worker`] when the proc-macro compile fails,
/// [`DriverError::Io`] when the dylib harvest or a store insert fails, and
/// [`DriverError::Ingest`] when two macro plans disagree on a shared
/// closure member's input identity (the ledger's drift refusal).
pub(crate) fn execute(
    plan: &ProcMacroPlan,
    prior: Option<&ProcMacroPrior>,
    exec: &mut ProcMacroExec<'_>,
    arena: &mut MappedStore,
    ledger: &mut ClosureLedger,
) -> Result<ProcMacroRun, DriverError> {
    let host_dylib = host_dylib_path(exec.smelt_dir, &plan.crate_name, &plan.version);
    fs::create_dir_all(
        host_dylib
            .parent()
            .expect("the host dylib path has a parent"),
    )
    .map_err(|error| io_error("the proc-macro-host dir failed", &error))?;

    // W47: the macro's own registry dep closure compiles first — topo order
    // (the plans are post-order), each rlib a real worker job whose
    // `--extern` set binds the closure members it links. The reuse ledger
    // keys each rlib by its whole input identity ([`macro_dep_input_key`]),
    // so a dep edit re-compiles exactly its reach.
    let ClosureCompiled {
        externs: macro_externs,
        dep_keys,
        members: closure,
        runs,
    } = compile_dep_closure(plan, exec, arena, ledger)?;
    let tree_fold = tree_fold(&plan.tree);

    // The decision layer (§3.1): the prior's recorded reads against the
    // current source content. No prior ⇒ the first run must execute to
    // discover the reads. The W47 gate extends the W42 source check with the
    // tree identity (a multi-file tree's any-file edit moves it) and the dep
    // closure identity (a dep edit moves its rlib key) — a stale identity
    // re-compiles, never a stale expansion. The proc-macro host path is the
    // stock path by construction (§3.1 "falls back to stock rustc" is
    // satisfied — no plugin is attempted), so `backend_failed` is always
    // false here and the §2.4.5 fallback record is not in play. The
    // manifest-reader classification rides the prior's recorded reads (a
    // read the compile served is in the ledger; the ledger is the
    // classification's ground truth), and the checkout identity is the real
    // workspace root's — the §3.1 "keyed checkout-local" carve-out the
    // sandbox key folds in exactly when the macro read its manifest.
    let mut reuse_rejections = Vec::new();
    let reuse = prior.and_then(|prior| {
        if prior.source == plan.source_key && prior.tree == tree_fold && prior.deps == dep_keys {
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

    let (ran, hit, dylib_key, reads, violations) = if let Some((dylib_key, prior_reads)) = reuse {
        // Reuse: the cached dylib serves from the CAS without a spawn.
        // Restore the dylib to its host path so the consumer's `--extern`
        // resolves the artifact of record (the same restore shape the
        // scheduler's `restore_rlib_from_cas` takes for rlibs).
        restore_dylib(arena, &dylib_key, &host_dylib)?;
        (false, true, dylib_key, prior_reads, Vec::new())
    } else {
        // Compile the proc-macro crate to a host dylib through a real worker
        // (stock rustc, the same compiler_entrypoint loop every lib unit
        // rides). `--crate-type proc-macro` + `--extern proc_macro` is the
        // cargo proc-macro compile shape; the W47 `--extern` set joins the
        // dep closure.
        let report = compile_dylib(plan, exec, &host_dylib, &macro_externs)?;
        let dylib_bytes = fs::read(&host_dylib)
            .map_err(|error| io_error(&format!("reading {}", host_dylib.display()), &error))?;
        let dylib_key = Key::of(&dylib_bytes);
        if !arena.contains(&dylib_key)? {
            arena.insert(dylib_key, Tag::Sandbox.pack(false), &dylib_bytes)?;
        }
        let mut reads = report.reads;
        // W47: the macro's ledger folds the dep rlibs it linked (§3.1 "every
        // read ... becomes part of the result's key", for the compile inputs
        // the join added).
        for key in &dep_keys {
            reads.push(Group::Source, *key);
        }
        // A fresh compile with no prior carries no gate evidence; a
        // recompile over a rejected prior carries the refusal's violations.
        (true, false, dylib_key, reads, reuse_rejections)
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
        tree: tree_fold,
        deps: dep_keys,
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
        closure: runs,
    };
    Ok(ProcMacroRun {
        outcome,
        dylib_path: host_dylib,
        prior,
        closure,
    })
}

/// The `--extern` pairs one macro compile job binds: crate name → rlib path.
type MacroExterns = Vec<(String, PathBuf)>;
/// The closure's rlib content keys, in dependency (topo) order — the macro
/// prior's dep identity.
type RlibKeys = Vec<Key>;

/// The macro's own dep-closure members as the consumer fold receives them:
/// (crate name, rlib path, rlib key) for every member. The pool propagates
/// these into each consumer's compile (the W48 `--extern` pairs + the
/// closure's `-L` search dir).
type ClosureMembers = Vec<(String, PathBuf, Key)>;

/// Compile (or ledger-restore) the macro plan's own registry dep closure:
/// topo order (the plans are post-order), each member's rlib a real worker
/// job whose `--extern` set binds the closure members it links. The reuse
/// ledger keys each rlib by its whole input identity
/// ([`macro_dep_input_key`]) — a dep edit re-compiles exactly its reach:
/// the rlib, the macro whose prior carried its key, the consumer. Returns
/// the closure map ((package, version) → crate name, rlib path, rlib key),
/// the rlib keys in dependency order (the macro prior's dep identity), and
/// the whole closure's members (the W48 consumer-side propagation's data).
fn compile_dep_closure(
    plan: &ProcMacroPlan,
    exec: &mut ProcMacroExec<'_>,
    arena: &mut MappedStore,
    ledger: &mut ClosureLedger,
) -> Result<ClosureCompiled, DriverError> {
    let deps_dir = exec.smelt_dir.join("proc-macro-host").join("deps");
    fs::create_dir_all(&deps_dir)
        .map_err(|error| io_error("the proc-macro-host deps dir failed", &error))?;
    let mut closure: BTreeMap<(String, String), (String, PathBuf, Key)> = BTreeMap::new();
    let mut dep_keys: Vec<Key> = Vec::new();
    let mut runs: Vec<ClosureMemberRun> = Vec::new();
    for dep in &plan.deps {
        // A member's own deps resolve either from this macro's earlier
        // (post-order) members or from the in-build ledger's earlier
        // macros' compiles — one lookup over both.
        let member_of = |package: &str, version: &str| -> (String, PathBuf, Key) {
            if let Some((name, path, key)) = closure.get(&(package.to_owned(), version.to_owned()))
            {
                return (name.clone(), path.clone(), *key);
            }
            let member = ledger
                .entry(package, version)
                .unwrap_or_else(|| panic!("the closure member {package} {version} resolved"));
            (
                member.crate_name.clone(),
                member.rlib_path.clone(),
                member.rlib_key,
            )
        };
        let externs: Vec<(String, PathBuf)> = dep
            .deps
            .iter()
            .map(|(package, version)| {
                let (crate_name, path, _) = member_of(package, version);
                (crate_name, path)
            })
            .collect();
        let extern_keys: Vec<Key> = dep
            .deps
            .iter()
            .map(|(package, version)| member_of(package, version).2)
            .collect();
        let input = macro_dep_input_key(dep, &extern_keys);
        // The in-build ledger first: an earlier macro's compile serves this
        // member without a spawn, its input identity verified against this
        // plan's own resolution (a disagreement is drift, refused loudly).
        if let Some(member) = ledger.entry(&dep.package, &dep.version) {
            if member.input != input {
                return Err(DriverError::Ingest(format!(
                    "two macro plans disagree on the shared closure member {} {} — \
                     the ledger serves one compile per input identity (the member \
                     compiled from {}, this plan resolves {}), never a guessed serve",
                    dep.package, dep.version, member.input, input
                )));
            }
            closure.insert(
                (dep.package.clone(), dep.version.clone()),
                (
                    member.crate_name.clone(),
                    member.rlib_path.clone(),
                    member.rlib_key,
                ),
            );
            dep_keys.push(member.rlib_key);
            runs.push(ClosureMemberRun {
                package: dep.package.clone(),
                version: dep.version.clone(),
                ran: false,
                hit: true,
            });
            continue;
        }
        let rlib_path = dep_rlib_path(exec.smelt_dir, &dep.crate_name, &dep.version);
        let (rlib_key, member_ran) =
            serve_closure_member(dep, exec, arena, &externs, input, &rlib_path)?;
        runs.push(ClosureMemberRun {
            package: dep.package.clone(),
            version: dep.version.clone(),
            ran: member_ran,
            hit: !member_ran,
        });
        ledger.insert(
            LedgerMember {
                crate_name: dep.crate_name.clone(),
                rlib_path: rlib_path.clone(),
                rlib_key,
                input,
            },
            &dep.package,
            &dep.version,
        );
        closure.insert(
            (dep.package.clone(), dep.version.clone()),
            (dep.crate_name.clone(), rlib_path, rlib_key),
        );
        dep_keys.push(rlib_key);
    }
    // The macro job's `--extern` set: the DIRECT dependency rows bind
    // explicitly (the names the macro's source spells, each bound to its
    // own resolved version — the W41 keying), and a transitive member binds
    // only when its crate name nothing already bound. A closure carrying
    // two versions of one name binds the direct row's version — one
    // `--extern` pair per name, never one pair per member (rustc refuses
    // the duplicate binding E0464 at the first use); the other version
    // serves the metadata walk through the `-L` search path.
    let macro_externs = macro_externs_of(plan, &closure);
    // W48: the whole closure as the consumer fold receives it — every
    // member's (crate name, rlib path, rlib key), the propagation's data.
    let members: ClosureMembers = closure.into_values().collect();
    Ok(ClosureCompiled {
        externs: macro_externs,
        dep_keys,
        members,
        runs,
    })
}

/// One macro's compiled dep closure: the `--extern` pairs the macro job
/// binds, the closure's rlib keys in the macro's own topo order (the macro
/// prior's dep identity), the members as the consumer fold receives them,
/// and the per-member run evidence the outcome row reports.
struct ClosureCompiled {
    externs: MacroExterns,
    dep_keys: RlibKeys,
    members: ClosureMembers,
    runs: Vec<ClosureMemberRun>,
}

/// The macro job's `--extern` set over the compiled closure: the DIRECT
/// dependency rows bind explicitly (the names the macro's source spells,
/// each bound to its own resolved version — the W41 keying), and a
/// transitive member binds only when its crate name nothing already bound.
/// A closure carrying two versions of one name binds the direct row's
/// version — one `--extern` pair per name, never one pair per member (rustc
/// refuses the duplicate binding E0464 at the first use); the other version
/// serves the metadata walk through the `-L` search path.
fn macro_externs_of(
    plan: &ProcMacroPlan,
    closure: &BTreeMap<(String, String), (String, PathBuf, Key)>,
) -> MacroExterns {
    let member_of = |package: &str, version: &str| -> (String, PathBuf) {
        let (name, path, _) = closure
            .get(&(package.to_owned(), version.to_owned()))
            .expect("the closure member resolved");
        (name.clone(), path.clone())
    };
    let mut externs: Vec<(String, PathBuf)> = Vec::new();
    for dep in &plan.deps {
        let key = (dep.package.clone(), dep.version.clone());
        if plan.direct.contains(&key) {
            externs.push(member_of(&dep.package, &dep.version));
        }
    }
    for dep in &plan.deps {
        let key = (dep.package.clone(), dep.version.clone());
        if plan.direct.contains(&key) {
            continue;
        }
        let (name, path) = member_of(&dep.package, &dep.version);
        if !externs.iter().any(|(bound, _)| bound == &name) {
            externs.push((name, path));
        }
    }
    externs
}

/// Serve ONE closure member: the committed store prior restores the cached
/// rlib when its input identity still matches ([`macro_dep_input_key`] —
/// the reuse gate the W47 ledger rides), otherwise the member compiles
/// fresh through a real worker and the prior stores under its new identity.
/// Returns the rlib's content key and whether this call compiled it (`ran`).
///
/// # Errors
///
/// Propagates the worker compile and the store failures.
fn serve_closure_member(
    dep: &MacroDepPlan,
    exec: &mut ProcMacroExec<'_>,
    arena: &mut MappedStore,
    externs: &[(String, PathBuf)],
    input: Key,
    rlib_path: &Path,
) -> Result<(Key, bool), DriverError> {
    let dep_prior = load_dep_prior(exec.records, &dep.package, &dep.version)?;
    if let Some(prior) = dep_prior.filter(|prior| prior.source == input) {
        // Reuse: the cached rlib serves from the CAS without a spawn.
        restore_dylib(arena, &prior.rlib, rlib_path)?;
        return Ok((prior.rlib, false));
    }
    let report = compile_dep_rlib(dep, exec, rlib_path, externs)?;
    let bytes = fs::read(rlib_path)
        .map_err(|error| io_error(&format!("reading {}", rlib_path.display()), &error))?;
    let key = Key::of(&bytes);
    if !arena.contains(&key)? {
        arena.insert(key, Tag::Sandbox.pack(false), &bytes)?;
    }
    store_dep_prior(
        exec.records,
        &dep.package,
        &dep.version,
        &MacroDepPrior {
            source: input,
            rlib: key,
            reads: report.reads,
        },
    )?;
    Ok((key, true))
}

/// The in-build closure ledger one pre-pass drives over — the per-macro
/// closure dedup, the plan's named residual ("the per-macro closure is not
/// deduplicated across TWO macro crates — two macros sharing syn each
/// compile their own", the W48 row carried by the W50-completion queue).
///
/// The members' cross-build reuse ledger rides the records store, whose
/// staged records are invisible to `get` until the pre-pass commits (the
/// W43 delta-chain contract) — so within ONE build the second macro
/// sharing a member never saw the first macro's just-stored prior and
/// re-spawned the same worker job. This ledger is the in-memory completion
/// of that store: one memo per pre-pass keyed (package, version); a member
/// compiles at most once per build (the first plan to miss every ledger —
/// memo and store — owns the real worker job) and every later macro's plan
/// serves from the memo, its run row reporting the serve honestly.
///
/// A memo hit still verifies the member's whole input identity
/// ([`macro_dep_input_key`]): two macro plans naming the same (package,
/// version) resolve the same lock row, the same cache tree, and the same
/// graph-resolved feature set, so their inputs agree — a disagreement is
/// engine drift and refuses loudly, never a guessed serve (§3.6 INV-01: a
/// key missing an input is a bug).
#[derive(Debug, Default)]
pub struct ClosureLedger {
    members: BTreeMap<(String, String), LedgerMember>,
}

/// One memoized closure member: the compiled rlib's identity and the input
/// key it compiled from.
#[derive(Clone, Debug)]
struct LedgerMember {
    crate_name: String,
    rlib_path: PathBuf,
    rlib_key: Key,
    input: Key,
}

impl ClosureLedger {
    /// An empty ledger (one per pre-pass, [`pool.rs::run_proc_macros`]).
    ///
    /// # Panics
    ///
    /// Never — the constructor exists for the `Default` symmetry the
    /// caller's `let mut ledger = ClosureLedger::default()` reads.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn entry(&self, package: &str, version: &str) -> Option<&LedgerMember> {
        self.members.get(&(package.to_owned(), version.to_owned()))
    }

    fn insert(&mut self, member: LedgerMember, package: &str, version: &str) {
        self.members
            .insert((package.to_owned(), version.to_owned()), member);
    }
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

/// Load the stored prior record for one dep-closure member `(package,
/// version)`, when one is on file.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store fails, or when a
/// stored record is corrupt (a short or mismatched body).
pub(crate) fn load_dep_prior(
    records: &mut FileStore,
    package: &str,
    version: &str,
) -> Result<Option<MacroDepPrior>, DriverError> {
    let key = macro_dep_prior_key(package, version);
    let Some((tag, bytes)) = records.get(&key)? else {
        return Ok(None);
    };
    let (kind, _) = Tag::unpack(tag).ok_or_else(|| {
        DriverError::Io(format!("the macro dep prior for {package} has a bad tag"))
    })?;
    if kind != Tag::Manifest {
        return Err(DriverError::Io(format!(
            "the macro dep prior for {package} is not a manifest"
        )));
    }
    MacroDepPrior::decode(&bytes)
        .map(Some)
        .map_err(|error| DriverError::Io(format!("the macro dep prior for {package}: {error}")))
}

/// Store the prior record for one dep-closure member `(package, version)`
/// under its fixed-address key.
///
/// # Errors
///
/// Propagates the records store's insert failure.
pub(crate) fn store_dep_prior(
    records: &mut FileStore,
    package: &str,
    version: &str,
    prior: &MacroDepPrior,
) -> Result<(), DriverError> {
    let key = macro_dep_prior_key(package, version);
    records.insert(key, Tag::Manifest.pack(false), &prior.encode())?;
    Ok(())
}

/// The rlib path one dep-closure member compiles to: the pre-pass's own
/// deps directory, the version-suffixed name the W41/W42 keying keeps
/// collision-free.
#[must_use]
fn dep_rlib_path(smelt_dir: &Path, crate_name: &str, version: &str) -> PathBuf {
    smelt_dir.join("proc-macro-host").join("deps").join(format!(
        "lib{}-{}.rlib",
        crate_name.replace('-', "_"),
        version.replace('-', "_")
    ))
}

/// Compile one dep-closure member to `rlib_path` through a real worker: a
/// short-lived pool sends one `--crate-type lib --emit=link` job (the same
/// `compiler_entrypoint` loop every lib unit rides), with `--extern` pairs
/// for the closure members the member links and `--cfg feature="…"` for its
/// resolved feature set. The source tree is served from the shared CAS
/// arena the worker reopens at `arena_path`. Returns the worker's reported
/// outputs and the source reads its VFS recorded.
fn compile_dep_rlib(
    dep: &MacroDepPlan,
    exec: &ProcMacroExec<'_>,
    rlib_path: &Path,
    externs: &[(String, PathBuf)],
) -> Result<Report, DriverError> {
    let mut pool = Pool::new(
        exec.driver,
        exec.arena_path,
        exec.incremental,
        exec.worker_count.max(1),
    );
    let mut args = vec![
        // The edition is the crate manifest's own (W35's per-manifest rule).
        format!("--edition={}", dep.edition.label()),
        "--crate-name".to_owned(),
        dep.crate_name.clone(),
        "--crate-type".to_owned(),
        "lib".to_owned(),
        "--emit=link".to_owned(),
        "-o".to_owned(),
        rlib_path.display().to_string(),
        // The W41 disambiguator extended into the pre-pass (the named
        // residual): a closure may carry two versions of one package, and
        // the macro session that loads BOTH hard-errors on colliding
        // `StableCrateId` values when neither compile carried a distinct
        // `-C metadata`. The `-o` pins the file name (the version-suffixed
        // path), so no `extra-filename` rides — the metadata hash is the
        // disambiguation.
        "-C".to_owned(),
        format!("metadata={}", macro_dep_disambiguator(dep)),
        // The closure's rlib directory: `--extern` binds the direct edges,
        // and rustc resolves a dep's own deps through the `-L` search path
        // (the main path's own rule, `pool.rs::rustc_args`).
        "-L".to_owned(),
        format!(
            "dependency={}",
            exec.smelt_dir
                .join("proc-macro-host")
                .join("deps")
                .display()
        ),
    ];
    // W40: the resolved feature set rides the argv, sorted (the unit's set
    // is a `BTreeSet`) — the cfgs cargo would pass.
    for feature in &dep.features {
        args.push("--cfg".to_owned());
        args.push(format!("feature=\"{feature}\""));
    }
    // W47: the closure members the member links join as explicit `--extern`
    // pairs — no search path, so two versions of one crate can never alias.
    for (name, path) in externs {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", path.display()));
    }
    args.push(dep.source_name.display().to_string());
    let job = Job {
        args,
        sources: dep.tree.iter().cloned().collect(),
        outputs: vec![rlib_path.to_path_buf()],
        plugin: None,
        env: BTreeMap::new(),
        incremental: false,
    };
    pool.send(0, &job)?;
    let outcome = loop {
        if let Some((0, result)) = pool.poll(POLL_TICK) {
            break result.map_err(|error| io_error("the macro dep worker died", &error))?;
        }
    };
    pool.shutdown()?;
    match outcome {
        Outcome::Ok(report) => {
            if report.outputs.iter().any(|path| path == rlib_path) {
                Ok(report)
            } else {
                Err(DriverError::Worker(format!(
                    "the macro dep crate {} compiled but produced no rlib",
                    dep.package
                )))
            }
        }
        Outcome::Fallback(reason, _timings) => Err(DriverError::Worker(format!(
            "the macro dep crate {} fell back unexpectedly: {reason}",
            dep.package
        ))),
        Outcome::Err(message) => Err(DriverError::Worker(format!(
            "the macro dep crate {} failed to compile: {message}",
            dep.package
        ))),
    }
}

/// Compile a package's proc-macro crate to `host_dylib` through a real worker:
/// a short-lived pool sends one `--crate-type proc-macro --extern proc_macro`
/// job, polls its outcome, and shuts down. The source is served from the
/// shared CAS arena the worker reopens at `arena_path`. Returns the worker's
/// reported outputs and the source reads its VFS recorded. W47: the job's
/// VFS table is the crate's FULL source tree, and the `--extern` set joins
/// the macro's own registry dep closure (`externs`).
fn compile_dylib(
    plan: &ProcMacroPlan,
    exec: &ProcMacroExec<'_>,
    host_dylib: &Path,
    externs: &[(String, PathBuf)],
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
    // proc-macro compile relies on). The crate's full tree rides under its
    // canonical VFS names; the bytes come from the CAS arena through the VFS.
    // The manifest is table-only: a macro whose source never opens it records
    // no read (§3.1 keys content-only), while a manifest-reading one resolves
    // its `include_str!("../Cargo.toml")` through the loader's normalized
    // lookup and the served read joins the ledger.
    let mut args = vec![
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
        // W47: the closure's rlib directory — `--extern` binds the direct
        // edges only, and rustc resolves a dep's own deps through the `-L`
        // search path (the main path's own rule, `pool.rs::rustc_args`).
        "-L".to_owned(),
        format!(
            "dependency={}",
            exec.smelt_dir
                .join("proc-macro-host")
                .join("deps")
                .display()
        ),
    ];
    // W40: the resolved feature set rides the argv, sorted — the cfgs cargo
    // would pass to the macro crate.
    for feature in &plan.features {
        args.push("--cfg".to_owned());
        args.push(format!("feature=\"{feature}\""));
    }
    // W47: the macro's own registry dep closure joins as explicit
    // `--extern` pairs — the join a macro that links its deps cannot
    // compile without, and the residual the W42 delivery named.
    for (name, path) in externs {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", path.display()));
    }
    args.push(plan.source_name.display().to_string());
    let job = Job {
        args,
        sources: plan.tree.iter().cloned().collect(),
        outputs: vec![host_dylib.to_path_buf()],
        plugin: None,
        env: BTreeMap::new(),
        incremental: true,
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
        Outcome::Fallback(reason, _timings) => Err(DriverError::Worker(format!(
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
            tree: tree_fold(&[(
                PathBuf::from("macrocrate/src/lib.rs"),
                Key::of(b"macrocrate/src/lib.rs"),
            )]),
            deps: vec![Key::of(b"dep rlib one"), Key::of(b"dep rlib two")],
            reads,
        };
        let bytes = prior.encode();
        let decoded = ProcMacroPrior::decode(&bytes).expect("the prior decodes");
        assert_eq!(decoded.source, prior.source);
        assert_eq!(decoded.dylib, prior.dylib);
        assert_eq!(decoded.tree, prior.tree, "the tree identity roundtrips");
        assert_eq!(
            decoded.deps, prior.deps,
            "the dep closure identity roundtrips"
        );
        assert_eq!(
            decoded.reads.key(),
            prior.reads.key(),
            "the recorded reads roundtrip"
        );
    }

    #[test]
    fn the_pre_w47_prior_record_still_decodes() {
        // The W42 record shape: source, dylib, reads — no tree fold, no dep
        // keys. It decodes with the unset tree marker and no dep identity,
        // so the W47 gate honestly re-compiles once against the live tree.
        let mut reads = ReadList::new();
        reads.push(Group::Source, Key::of(b"macrocrate/src/lib.rs"));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(Key::of(b"macrocrate/src/lib.rs").as_bytes());
        bytes.extend_from_slice(Key::of(b"the compiled dylib bytes").as_bytes());
        let encoded = reads.encode();
        bytes.extend_from_slice(
            &u64::try_from(encoded.len())
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        bytes.extend_from_slice(&encoded);
        let decoded = ProcMacroPrior::decode(&bytes).expect("the legacy prior decodes");
        assert_eq!(decoded.tree, tree_unset(), "the unset tree marker rides");
        assert!(
            decoded.deps.is_empty(),
            "the legacy record carries no dep closure identity"
        );
    }

    #[test]
    fn the_tree_fold_moves_on_any_tree_file_edit() {
        let lib = Key::of(b"lib.rs bytes");
        let manifest = Key::of(b"Cargo.toml bytes");
        let one = tree_fold(&[
            (PathBuf::from("m/Cargo.toml"), manifest),
            (PathBuf::from("m/src/lib.rs"), lib),
        ]);
        // The same tree folds identically.
        assert_eq!(
            one,
            tree_fold(&[
                (PathBuf::from("m/Cargo.toml"), manifest),
                (PathBuf::from("m/src/lib.rs"), lib),
            ])
        );
        // A submodule's edit (its content key moved) moves the fold — the
        // W42 gate keyed the lib root alone, which this edit slips past.
        let edited_inner = tree_fold(&[
            (PathBuf::from("m/Cargo.toml"), manifest),
            (PathBuf::from("m/src/lib.rs"), lib),
            (PathBuf::from("m/src/deep.rs"), Key::of(b"EDITED")),
        ]);
        let original_inner = tree_fold(&[
            (PathBuf::from("m/Cargo.toml"), manifest),
            (PathBuf::from("m/src/lib.rs"), lib),
            (PathBuf::from("m/src/deep.rs"), Key::of(b"ORIGINAL")),
        ]);
        assert_ne!(one, edited_inner, "a tree edit moves the identity");
        assert_ne!(edited_inner, original_inner, "the fold keys content");
    }

    #[test]
    fn the_macro_dep_input_key_moves_on_any_input_edit() {
        let dep = MacroDepPlan {
            package: "dep-one".to_owned(),
            version: "1.0.0".to_owned(),
            crate_name: "dep_one".to_owned(),
            edition: Edition::E2018,
            source_key: Key::of(b"dep src"),
            source_name: PathBuf::from("dep-one-1.0.0/src/lib.rs"),
            manifest_key: Key::of(b"dep manifest"),
            tree: vec![(
                PathBuf::from("dep-one-1.0.0/src/lib.rs"),
                Key::of(b"dep src"),
            )],
            features: BTreeSet::new(),
            deps: Vec::new(),
        };
        let base = macro_dep_input_key(&dep, &[]);
        assert_eq!(
            base,
            macro_dep_input_key(&dep, &[]),
            "the identity is stable"
        );
        // A dep's own dep edit (its rlib key moved) moves the input identity.
        assert_ne!(
            base,
            macro_dep_input_key(&dep, &[Key::of(b"a moved dep rlib")]),
            "a dep edit re-compiles the member that links it"
        );
        // The slot keys (package, version): two versions never alias.
        let mut other = dep.clone();
        other.version = "2.0.0".to_owned();
        assert_ne!(
            base,
            macro_dep_input_key(&other, &[]),
            "the version is part of the input identity"
        );
    }

    #[test]
    fn the_macro_dep_prior_key_is_stable_and_distinct() {
        let a = macro_dep_prior_key("dep-one", "1.0.0");
        assert_eq!(
            a,
            macro_dep_prior_key("dep-one", "1.0.0"),
            "the slot is stable"
        );
        assert_ne!(
            a,
            macro_dep_prior_key("dep-one", "2.0.0"),
            "the version is part of the slot identity"
        );
        assert_ne!(
            a,
            macro_dep_prior_key("dep-two", "1.0.0"),
            "distinct packages file under distinct slots"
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
