//! The resident pool and the build coordinator: `Command::spawn` × N, one
//! unit DAG, one generation record.
//!
//! §2.3.1/§2.3.2 of `docs/ARCHITECTURE.md` own the pool: workers are
//! persistent *processes* ([`Pool`]); a worker that died — reported an
//! error and exited, or crashed outright — is respawned on its next job,
//! and a unit's partial state is never visible because the CAS commit
//! (§2.2.1) is the only publication point. §1.4's build lifecycle owns the
//! engine: ingest the graph by content ([`smelt_cas::Graph::ingest`], never
//! running cargo), schedule the units across the pool in dependency order,
//! commit the new generation, and answer the no-op path from the stored
//! generation's read-lists ([`smelt_cas::explain`] is the decision core;
//! this module only feeds it).
//!
//! Slice scope (row M2): the units are workspace lib targets with default
//! `src/lib.rs` roots; each compile emits `--emit=link,metadata`, the
//! `.rmeta` joins the shared arena under the output rlib's path (§2.3.4's
//! ingest, W08), the `-Zcodegen-backend` plugin is attempted per unit
//! with a recorded fallback re-invoking stock LLVM (§2.4.5, W11), and
//! every session compiles with `-Cincremental` over the per-root RAM
//! directory ([`incremental_root`], §2.3.5 W09) so a warm session loads
//! the dep-graph its predecessor saved. The
//! FE/CG two-phase scheduler (§2.3.6), Forge's real emit (W12), and
//! release linking (§2.5.6) are later slices of the same row.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use smelt_cas::{
    Error, FileStore, Graph, Group, Key, Lockfile, Manifest, MappedStore, Profile, ReadList, Store,
    Tag, TargetKind, Unit, explain, metadata_key,
};

use crate::proto::{Job, Outcome, Request, read_handshake, read_outcome, write_request};

/// Every way the driver's coordinator can fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverError {
    /// A filesystem or pipe failure; the string names the context.
    Io(String),
    /// A worker refused a job or died on it; the string is the worker's
    /// diagnostic.
    Worker(String),
    /// The fixture's `Cargo.lock` or manifests did not ingest (§2.1).
    Ingest(String),
}

impl fmt::Display for DriverError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "driver I/O failed: {message}"),
            Self::Worker(message) => write!(formatter, "worker failed: {message}"),
            Self::Ingest(message) => write!(formatter, "ingestion failed: {message}"),
        }
    }
}

impl std::error::Error for DriverError {}

impl From<Error> for DriverError {
    fn from(error: Error) -> Self {
        Self::Io(error.to_string())
    }
}

fn io_error(context: &str, error: &std::io::Error) -> DriverError {
    DriverError::Io(format!("{context}: {error}"))
}

/// What one unit's compile harvested: the outcome, the record the
/// generation keeps, and the unit's committed metadata pair (output rmeta
/// path and content key) when the unit carries one.
type HarvestedUnit = (UnitOutcome, UnitRecord, Option<(PathBuf, Key)>);

/// One spawned worker process: a persistent loop over its pipe pair.
struct WorkerProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// The store the plugin's per-crate fallback records live in (§2.4.5):
/// beside the arena, named by the coordinator, verified by the worker.
fn fallbacks_path(arena: &Path) -> PathBuf {
    arena
        .parent()
        .unwrap_or(Path::new("."))
        .join("fallbacks.cas")
}

/// The per-root incremental directory (§2.3.5, D-07): beside the build's
/// own outputs (`target/smelt/incremental`), so the store shares the
/// outputs' filesystem. Measured constraint: rustc's work-product reuse
/// breaks when the incremental store sits on a *different* filesystem
/// than the outputs — a warm session whose cached objects live on tmpfs
/// while the rlib lands on disk recomputes codegen every time (the
/// cached object's mtime moves). D-07 prefers a RAM directory; on this
/// kernel that preference defeats the reuse the same subsection exists
/// for, so the store lives beside the outputs and the RAM residency is
/// the plan drift §5 W09's completion notes report. Keyed by the build
/// root by construction (the store is inside it), so two checkouts never
/// share one while every build of one root re-opens the same store. The
/// worker creates the directory when missing and never deletes it;
/// superseded stores are the M4 `smelt gc` row's reaping business, and a
/// killed worker leaves nothing behind because the directory is shared,
/// not per session.
#[must_use]
pub fn incremental_root(root: &Path) -> PathBuf {
    root.join("target/smelt/incremental")
}

/// The persistent worker pool (§2.3.1): up to N processes, spawned on
/// demand, driven one job at a time, respawned on death.
pub struct Pool {
    driver: PathBuf,
    arena: PathBuf,
    /// The per-root RAM incremental directory every worker compiles with
    /// (§2.3.5, D-07); it rides the spawn env, not the job, so a worker's
    /// every session re-opens the same dep-graph store.
    incremental: PathBuf,
    slots: Vec<Option<WorkerProc>>,
    next: usize,
}

impl Pool {
    /// Reserve a pool of `count` workers over the shared arena. Processes
    /// spawn on the first job that reaches their slot, so an idle pool
    /// holds no arena mappings. The fallback records store (§2.4.5) is
    /// derived from the arena's directory, exactly as the workers will
    /// find it, and the incremental directory (§2.3.5) is the coordinator's
    /// per-root RAM store.
    #[must_use]
    pub fn new(driver: &Path, arena: &Path, incremental: &Path, count: usize) -> Self {
        Self {
            driver: driver.to_path_buf(),
            arena: arena.to_path_buf(),
            incremental: incremental.to_path_buf(),
            slots: (0..count).map(|_| None).collect(),
            next: 0,
        }
    }

    /// Run one job on the pool: round-robin over the slots, respawning any
    /// dead worker once (§2.3.2 crash recovery), and failing the job only
    /// when the respawn fails twice.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Worker`] when a worker reports the job as
    /// failed, and [`DriverError::Io`] when the pipes or the respawn fail.
    /// # Panics
    ///
    /// Panics only on an internal invariant breach: a slot that the
    /// function itself just filled, which cannot be vacant.
    pub fn submit(&mut self, job: &Job) -> Result<Outcome, DriverError> {
        let slot = self.next;
        self.next = (self.next + 1) % self.slots.len();
        for _ in 0..2 {
            if self.slots[slot].is_none() {
                self.slots[slot] = Some(self.spawn_worker()?);
            }
            let worker = self.slots[slot].as_mut().expect("the slot was just filled");
            if write_request(&mut worker.stdin, &Request::Run(job.clone())).is_err()
                || worker.stdin.flush().is_err()
            {
                // The worker died between jobs (a crash). Retire the slot
                // and let the loop respawn it.
                self.retire(slot);
                continue;
            }
            return match read_outcome(&mut worker.stdout) {
                Ok(Outcome::Ok(report)) => Ok(Outcome::Ok(report)),
                Ok(Outcome::Fallback(reason)) => {
                    // §2.4.5: the recorded reason is the re-invocation's
                    // mandate. The worker exits after reporting; retire the
                    // slot so the re-invocation lands on a fresh process.
                    self.retire(slot);
                    Ok(Outcome::Fallback(reason))
                }
                Ok(Outcome::Err(message)) => {
                    // A reported failure means the session is poisoned;
                    // the worker exits nonzero itself. Retire and fail.
                    self.retire(slot);
                    Err(DriverError::Worker(message))
                }
                Err(error) => {
                    self.retire(slot);
                    Err(io_error("the worker's report could not be read", &error))
                }
            };
        }
        Err(DriverError::Io(format!(
            "the worker at slot {slot} could not be respawned"
        )))
    }

    /// Drain every live worker and collect the processes.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Io`] when a drain write fails.
    pub fn shutdown(&mut self) -> Result<(), DriverError> {
        for slot in &mut self.slots {
            if let Some(mut worker) = slot.take() {
                if write_request(&mut worker.stdin, &Request::Quit).is_ok() {
                    let _ = worker.stdin.flush();
                }
                let _ = worker.child.wait();
            }
        }
        Ok(())
    }

    fn spawn_worker(&self) -> Result<WorkerProc, DriverError> {
        let mut spawn = Command::new(&self.driver);
        spawn
            .arg("worker")
            .env("SMELT_DRIVER_ARENA", &self.arena)
            // §2.4.1 (D-03): the coordinator names the arena for the plugin
            // under `SMELT_CAS`, and the fallback records store beside it.
            .env("SMELT_CAS", &self.arena)
            .env("SMELT_FALLBACKS", fallbacks_path(&self.arena))
            // §2.3.5 (W09): the coordinator names the per-root RAM
            // incremental directory; every session re-opens its dep-graph.
            .env("SMELT_DRIVER_INCREMENTAL_DIR", &self.incremental)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // The rustc private crates are dynamic libraries in the sysroot;
        // the worker process finds them through the loader path.
        if let Some(libdir) = sysroot_libdir() {
            spawn.env("LD_LIBRARY_PATH", loader_path(&libdir));
        }
        let mut child = spawn
            .spawn()
            .map_err(|error| io_error("the worker process failed to spawn", &error))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DriverError::Io("the worker's stdin was closed".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DriverError::Io("the worker's stdout was closed".to_owned()))?;
        // §2.3.1: the protocol version is handshaken before the first
        // request, so a version mismatch fails at spawn, never mid-job.
        let mut buffered = BufReader::new(stdout);
        read_handshake(&mut buffered)
            .map_err(|error| io_error("the worker's protocol version disagrees", &error))?;
        Ok(WorkerProc {
            child,
            stdin,
            stdout: buffered,
        })
    }

    fn retire(&mut self, slot: usize) {
        if let Some(mut worker) = self.slots[slot].take() {
            let _ = worker.child.kill();
            let _ = worker.child.wait();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// The unit record one generation keeps per workspace lib: the unit's key,
/// the read-list that justified its answer, and the output keys.
#[derive(Clone, Debug)]
pub struct UnitRecord {
    /// The package the unit belongs to.
    pub package: String,
    /// The lib target name (the unit's crate name).
    pub name: String,
    /// The unit's content key (§2.1: `package × profile × target`).
    pub unit_key: Key,
    /// The recorded inputs the unit's answer is valid under (§3.6
    /// invariant 1).
    pub read_list: ReadList,
    /// The outputs the unit produced: path, and the content key of the
    /// bytes at that path.
    pub outputs: Vec<(PathBuf, Key)>,
}

/// The generation certificate (§2.1): the record keys of the latest
/// generation and the one it replaced, so the no-op path is one probe and
/// `smelt why` can diff a rerun.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Certificate {
    /// The latest generation's record key.
    pub latest: Key,
    /// The generation the latest replaced, if there was one.
    pub prior: Option<Key>,
}

impl Certificate {
    /// The 64-byte certificate body: latest key, then the prior key (zeros
    /// for a first generation).
    fn encode(self) -> Vec<u8> {
        let mut wire = Vec::with_capacity(64);
        wire.extend_from_slice(self.latest.as_bytes());
        wire.extend_from_slice(self.prior.unwrap_or(Key::from_bytes([0_u8; 32])).as_bytes());
        wire
    }

    /// Decode a certificate body.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Io`] when the body is not 64 bytes.
    fn decode(bytes: &[u8]) -> Result<Self, DriverError> {
        if bytes.len() != 64 {
            return Err(DriverError::Io("a certificate must be 64 bytes".to_owned()));
        }
        let latest = Key::from_bytes(bytes[..32].try_into().expect("the slice is 32 bytes"));
        let prior_raw = bytes[32..].try_into().expect("the slice is 32 bytes");
        let prior = Key::from_bytes(prior_raw);
        Ok(Self {
            latest,
            prior: (prior != Key::from_bytes([0_u8; 32])).then_some(prior),
        })
    }
}

/// The domain key the *latest* generation certificate lives under for a
/// root. The record itself is content-addressed by its bytes; the
/// certificate is the fixed-address pointer (§2.1: one CAS probe of the
/// certificate is the no-op path).
#[must_use]
pub fn generation_certificate_key(root: &Path) -> Key {
    Key::domain("smelt generation 1", &[root.as_os_str().as_encoded_bytes()])
}

/// One committed generation: every unit's record.
#[derive(Clone, Debug, Default)]
pub struct GenerationRecord {
    /// The unit records, in the order the units were scheduled.
    pub units: Vec<UnitRecord>,
}

impl GenerationRecord {
    /// Encode the record for the CAS: counts and raw keys and encoded
    /// read-lists, framed like the wire protocol. The encoding is
    /// deterministic, so the record's content key is stable.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut wire = Vec::new();
        write_string(&mut wire, "generation 1");
        wire.extend_from_slice(&self.units.len().to_le_bytes());
        for unit in &self.units {
            write_string(&mut wire, &unit.package);
            write_string(&mut wire, &unit.name);
            wire.extend_from_slice(unit.unit_key.as_bytes());
            let reads = unit.read_list.encode();
            wire.extend_from_slice(&(reads.len() as u64).to_le_bytes());
            wire.extend_from_slice(&reads);
            wire.extend_from_slice(&(unit.outputs.len() as u64).to_le_bytes());
            for (path, key) in &unit.outputs {
                let text = path.to_string_lossy();
                wire.extend_from_slice(&(text.len() as u64).to_le_bytes());
                wire.extend_from_slice(text.as_bytes());
                wire.extend_from_slice(key.as_bytes());
            }
        }
        wire
    }

    /// Decode a record's bytes.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Io`] when the framing is corrupt.
    pub fn decode(bytes: &[u8]) -> Result<Self, DriverError> {
        let mut cursor = 0_usize;
        let magic = read_string(bytes, &mut cursor)?;
        if magic != "generation 1" {
            return Err(DriverError::Io(
                "the record is not a generation record".to_owned(),
            ));
        }
        let unit_count = read_u64(bytes, &mut cursor)?;
        let mut units = Vec::new();
        for _ in 0..unit_count {
            let package = read_string(bytes, &mut cursor)?;
            let name = read_string(bytes, &mut cursor)?;
            let unit_raw = read_raw(bytes, &mut cursor, 32)?;
            let unit_key = Key::from_bytes(
                unit_raw
                    .try_into()
                    .map_err(|_| DriverError::Io("a unit key did not fit".to_owned()))?,
            );
            let read_len = usize::try_from(read_u64(bytes, &mut cursor)?)
                .map_err(|_| DriverError::Io("a read-list length overflowed".to_owned()))?;
            let read_bytes = read_raw(bytes, &mut cursor, read_len)?;
            let read_list = ReadList::decode(read_bytes).map_err(|error| {
                DriverError::Io(format!("a read-list failed to decode: {error}"))
            })?;
            let output_count = read_u64(bytes, &mut cursor)?;
            let mut outputs = Vec::new();
            for _ in 0..output_count {
                let path = PathBuf::from(read_string(bytes, &mut cursor)?);
                let key_raw = read_raw(bytes, &mut cursor, 32)?;
                let key = Key::from_bytes(
                    key_raw
                        .try_into()
                        .map_err(|_| DriverError::Io("an output key did not fit".to_owned()))?,
                );
                outputs.push((path, key));
            }
            units.push(UnitRecord {
                package,
                name,
                unit_key,
                read_list,
                outputs,
            });
        }
        Ok(Self { units })
    }
}

fn write_string(wire: &mut Vec<u8>, value: &str) {
    wire.extend_from_slice(&(value.len() as u64).to_le_bytes());
    wire.extend_from_slice(value.as_bytes());
}

fn read_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, DriverError> {
    if bytes.len() < *cursor + 8 {
        return Err(DriverError::Io("a record ended mid-field".to_owned()));
    }
    let mut raw = [0_u8; 8];
    raw.copy_from_slice(&bytes[*cursor..*cursor + 8]);
    *cursor += 8;
    Ok(u64::from_le_bytes(raw))
}

fn read_raw<'a>(bytes: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], DriverError> {
    if bytes.len() < *cursor + len {
        return Err(DriverError::Io("a record ended mid-field".to_owned()));
    }
    let raw = &bytes[*cursor..*cursor + len];
    *cursor += len;
    Ok(raw)
}

fn read_string(bytes: &[u8], cursor: &mut usize) -> Result<String, DriverError> {
    let len = usize::try_from(read_u64(bytes, cursor)?)
        .map_err(|_| DriverError::Io("a record length overflowed".to_owned()))?;
    let raw = read_raw(bytes, cursor, len)?;
    String::from_utf8(raw.to_vec())
        .map_err(|_| DriverError::Io("a record string was not UTF-8".to_owned()))
}

/// The build's answer: what ran, what reused, and the generation committed.
#[derive(Clone, Debug)]
pub struct BuildReport {
    /// The committed generation number (the records store's generation).
    pub generation: u64,
    /// Whether the no-op path answered: stored reads match the current
    /// inputs and every output exists, so no worker was spawned.
    pub already_built: bool,
    /// One line per workspace lib unit, in schedule order.
    pub units: Vec<UnitOutcome>,
}

/// One unit's answer in a [`BuildReport`].
#[derive(Clone, Debug)]
pub struct UnitOutcome {
    /// The package the unit belongs to.
    pub package: String,
    /// The lib target name (the unit's crate name).
    pub name: String,
    /// The profile the unit built under.
    pub profile: Profile,
    /// The primary output path (the rlib).
    pub rlib: PathBuf,
    /// The content key of the output bytes.
    pub output_key: Key,
    /// Whether this run rebuilt the unit.
    pub rebuilt: bool,
}

/// A build request over a fixture workspace.
#[derive(Clone, Debug)]
pub struct BuildRequest {
    /// The workspace root (the fixture directory).
    pub root: PathBuf,
    /// How many workers the pool may hold.
    pub workers: usize,
    /// The driver binary to spawn; `None` locates it beside this process,
    /// then on `PATH`. Tests pass the cargo-built binary explicitly.
    pub driver: Option<PathBuf>,
    /// The `-Zcodegen-backend` dylib to attempt every unit with (§2.4.1);
    /// a recorded fallback re-invokes the unit without it (§2.4.5).
    /// `None` locates the plugin beside the driver binary, so a workspace
    /// that builds `smelt-codegen` attempts the backend automatically.
    pub plugin: Option<PathBuf>,
    /// Extra rustc flags every unit compiles with, appended after the
    /// stock argv and folded into the unit's `Flags` read-list group
    /// (§2.1: features fold into unit identity). The codegen tiers drive
    /// this: W12's `-O0` acceptance builds the dev tier with overflow
    /// checks off (the D-04 v1 subset's arithmetic is the Forge core's
    /// unchecked word ops), and W13's release tier passes
    /// `-Copt-level=2`. Empty by default: the stock argv is unchanged.
    pub flags: Vec<String>,
}

/// The build engine (§1.4 steps 1–6, slice 1): ingest, decide, schedule,
/// harvest, commit.
///
/// # Errors
///
/// Returns [`DriverError::Ingest`] when the fixture does not parse,
/// [`DriverError::Worker`] when a compile fails, and [`DriverError::Io`]
/// for storage failures.
pub fn run_build(request: &BuildRequest) -> Result<BuildReport, DriverError> {
    let graph = ingest_fixture(&request.root)?;
    let lib_units = schedule(&graph);

    let smelt_dir = request.root.join("target/smelt");
    fs::create_dir_all(&smelt_dir).map_err(|error| io_error("the build dir failed", &error))?;
    let out_dir = smelt_dir.join("out");
    fs::create_dir_all(&out_dir).map_err(|error| io_error("the out dir failed", &error))?;
    let arena_path = smelt_dir.join("arena.cas");
    let records_path = smelt_dir.join("records.cas");

    // Ingest by content: every source is hashed into the shared arena, so
    // the workers never read a source from disk (§1.4 step 2, §2.3.3).
    let mut arena = open_arena(&arena_path)?;
    let unit_sources = ingest_sources(&mut arena, &request.root, &graph, &lib_units)?;
    arena.commit()?;
    arena.flush()?;

    // The decision layer is the cas read-list core: reconstruct what the
    // last generation recorded, then explain each unit against its current
    // inputs (§1.4 build step 1: "if cert==last_answer ... already built").
    let mut records = open_records(&records_path)?;
    let cert_key = generation_certificate_key(&request.root);
    let certificate = load_certificate(&mut records, &cert_key)?;
    let prior = load_record(&mut records, certificate.map(|cert| cert.latest))?;

    let driver = request.driver.clone().unwrap_or_else(driver_binary);
    let pass = BuildPass {
        request,
        graph: &graph,
        lib_units: &lib_units,
        unit_sources: &unit_sources,
        out_dir: &out_dir,
        prior_by_unit: prior_by_unit_of(prior.as_ref()),
        plugin: request.plugin.clone().or_else(|| plugin_beside(&driver)),
    };
    let answer = drive_units(&pass, &arena_path, prior.as_ref(), &mut records, &mut arena)?;
    let generation = commit_generation(&mut records, &cert_key, certificate, &answer.unit_records)?;
    records.flush()?;

    let units = lib_units
        .iter()
        .filter_map(|index| answer.outcomes.get(index).cloned())
        .collect();
    Ok(BuildReport {
        generation,
        already_built: answer.already_built,
        units,
    })
}

/// The context one build pass drives units over: the request, the scheduled
/// unit slice, the prepared source tables, the output directory, and the
/// prior generation keyed by unit.
struct BuildPass<'a> {
    request: &'a BuildRequest,
    graph: &'a Graph,
    lib_units: &'a [usize],
    unit_sources: &'a BTreeMap<usize, Vec<(PathBuf, Key)>>,
    out_dir: &'a Path,
    prior_by_unit: BTreeMap<Key, &'a UnitRecord>,
    /// The `-Zcodegen-backend` dylib each stale unit attempts (§2.4.1);
    /// `None` after a recorded fallback fired the stock re-invocation.
    plugin: Option<PathBuf>,
}

/// What one build pass produced: the per-unit outcomes in the schedule's
/// index space, the records the new generation keeps, and whether the
/// no-op path answered (§1.4 build step 1).
struct BuildAnswer {
    outcomes: BTreeMap<usize, UnitOutcome>,
    unit_records: Vec<UnitRecord>,
    already_built: bool,
}

/// The prior generation keyed by unit key; empty on a first build.
fn prior_by_unit_of(prior: Option<&GenerationRecord>) -> BTreeMap<Key, &UnitRecord> {
    prior
        .map(|record| {
            record
                .units
                .iter()
                .map(|unit| (unit.unit_key, unit))
                .collect()
        })
        .unwrap_or_default()
}

/// One pass in dependency order (§1.4 build step 3, slice 1: serial dispatch
/// over the pool; the two-phase FE/CG scheduler is §2.3.6's later slice).
/// Each unit's decision runs on the cas explain core against its current
/// inputs; a stale unit is submitted and harvested immediately so its
/// dependents' --extern edges bind to the fresh output. W08's ingest rides
/// the same harvest: the unit's `.rmeta` is committed into the shared arena
/// under its output rlib's path before any dependent is scheduled, and the
/// committed metadata's content key folds into the dependents' `deps`
/// read-list group — the served bytes' key is what `smelt why` diffs.
fn drive_units(
    pass: &BuildPass<'_>,
    arena_path: &Path,
    prior: Option<&GenerationRecord>,
    records: &mut FileStore,
    arena: &mut MappedStore,
) -> Result<BuildAnswer, DriverError> {
    let mut outcomes: BTreeMap<usize, UnitOutcome> = BTreeMap::new();
    let mut unit_records: Vec<UnitRecord> = Vec::new();
    // The metadata each completed unit carries: (output rlib path,
    // content key of its committed `.rmeta` bytes) — the table the
    // dependents' `deps` group folds in.
    let mut metadata: BTreeMap<usize, (PathBuf, Key)> = BTreeMap::new();
    let driver = pass.request.driver.clone().unwrap_or_else(driver_binary);
    let incremental = incremental_root(&pass.request.root);
    let mut pool = Pool::new(
        &driver,
        arena_path,
        &incremental,
        pass.request.workers.max(1),
    );
    let mut already_built = prior.is_some();
    for &index in pass.lib_units {
        let unit = &pass.graph.units()[index];
        let dep_pairs: Vec<(String, PathBuf)> = unit
            .deps
            .iter()
            .filter_map(|dep| {
                outcomes
                    .get(dep)
                    .map(|outcome| (outcome.name.clone(), outcome.rlib.clone()))
            })
            .collect();
        let dep_keys: Vec<Key> = unit
            .deps
            .iter()
            .filter_map(|dep| outcomes.get(dep).map(|outcome| outcome.output_key))
            .collect();
        let dep_metadata: Vec<(PathBuf, Key)> = unit
            .deps
            .iter()
            .filter_map(|dep| metadata.get(dep).cloned())
            .collect();
        let mut args = rustc_args(unit, &dep_pairs, pass.out_dir, &pass.request.root);
        args.extend(pass.request.flags.iter().cloned());
        let mut joined_args = Vec::new();
        for arg in &args {
            joined_args.extend_from_slice(arg.as_bytes());
            joined_args.push(b'\n');
        }
        let flags_key = Key::domain("smelt flags 1", &[&joined_args]);
        let link_key = Key::domain("smelt link 1", &[unit.name.as_bytes()]);

        let mut current = ReadList::new();
        for (_, key) in &pass.unit_sources[&index] {
            current.push(Group::Source, *key);
        }
        for key in &dep_keys {
            current.push(Group::Deps, *key);
        }
        // The metadata the bridge will serve this unit's session from the
        // arena (§2.3.4): its content key joins the `deps` group, so a
        // dependency whose metadata changed invalidates the dependent
        // (§3.6 invariant 1) and `smelt why` names the group.
        for (_, key) in &dep_metadata {
            current.push(Group::Deps, *key);
        }
        current.push(Group::Link, link_key);
        current.push(Group::Flags, flags_key);

        let rlib = pass.out_dir.join(format!("lib{}.rlib", unit.name));
        let reusable = pass.prior_by_unit.get(&unit.key).is_some_and(|record| {
            explain(&record.read_list, &current).is_clean()
                && record.outputs.iter().any(|(path, key)| {
                    *path == rlib && fs::read(path).is_ok_and(|bytes| Key::of(&bytes) == *key)
                })
        });
        if reusable {
            let (outcome, record, unit_metadata) =
                reused_outcome(pass.prior_by_unit[&unit.key], &rlib, unit, current)?;
            outcomes.insert(index, outcome);
            unit_records.push(record);
            if let Some(pair) = unit_metadata {
                metadata.insert(index, pair);
            }
        } else {
            already_built = false;
            let (outcome, record, unit_metadata) =
                compile_unit(&mut pool, pass, index, &args, current, records, arena)?;
            outcomes.insert(index, outcome);
            unit_records.push(record);
            metadata.insert(index, unit_metadata);
        }
    }
    pool.shutdown()?;
    Ok(BuildAnswer {
        outcomes,
        unit_records,
        already_built,
    })
}

/// Hash every lib unit's source into the shared arena and return the
/// per-unit (path, key) tables (§1.4 build step 2).
fn ingest_sources(
    arena: &mut MappedStore,
    root: &Path,
    graph: &Graph,
    lib_units: &[usize],
) -> Result<BTreeMap<usize, Vec<(PathBuf, Key)>>, DriverError> {
    let mut unit_sources: BTreeMap<usize, Vec<(PathBuf, Key)>> = BTreeMap::new();
    for &index in lib_units {
        let unit = &graph.units()[index];
        let source_path = unit_source_path(root, &unit.package);
        let bytes = fs::read(&source_path)
            .map_err(|error| io_error(&format!("reading {}", source_path.display()), &error))?;
        let key = Key::of(&bytes);
        if !arena.contains(&key)? {
            arena.insert(key, Tag::Blob.pack(false), &bytes)?;
        }
        unit_sources.insert(index, vec![(source_path, key)]);
    }
    Ok(unit_sources)
}

/// The outcome and record a reusable unit carries into the new generation:
/// the prior output, verified by content, re-wrapped (§1.4 build step 1).
/// The record keeps the unit's full output list — the rlib it verified and
/// the `.rmeta` whose record the arena still carries — so the dependents'
/// `deps` group folds the metadata key across generations (W08).
fn reused_outcome(
    record: &UnitRecord,
    rlib: &Path,
    unit: &Unit,
    current: ReadList,
) -> Result<HarvestedUnit, DriverError> {
    let (path, key) = record
        .outputs
        .iter()
        .find(|(path, _)| path.as_path() == rlib)
        .map(|(path, key)| (path.clone(), *key))
        .ok_or_else(|| DriverError::Io("a reusable unit lost its output".to_owned()))?;
    let metadata = record
        .outputs
        .iter()
        .find(|(path, _)| path.as_path() == rmeta_of(rlib))
        .map(|(path, key)| (path.clone(), *key));
    Ok((
        UnitOutcome {
            package: unit.package.clone(),
            name: unit.name.clone(),
            profile: unit.profile,
            rlib: path.clone(),
            output_key: key,
            rebuilt: false,
        },
        UnitRecord {
            package: unit.package.clone(),
            name: unit.name.clone(),
            unit_key: unit.key,
            read_list: current,
            outputs: record.outputs.clone(),
        },
        metadata,
    ))
}

/// The standalone `.rmeta` output that rides beside an rlib: the same stem
/// with the metadata extension (`--emit=link,metadata` writes both).
fn rmeta_of(rlib: &Path) -> PathBuf {
    rlib.with_extension("rmeta")
}

/// Submit one stale unit to the pool, harvest its output, key and store the
/// bytes, and return the outcome and record the generation keeps. When a
/// plugin is in play (§2.4.1) the first attempt loads the backend; a
/// recorded fallback re-invokes the unit without it — the exact stock-LLVM
/// command the no-plugin path runs (§2.4.5).
///
/// W08's ingest edge: the session compiles with `--emit=link,metadata`, so
/// the harvest reads the `.rmeta` beside the rlib and commits it into the
/// shared arena under [`metadata_key`] of the rlib's path — the fixed
/// address the backend's bridge probes (§2.3.4) — before the dependents
/// are scheduled. The commit flips a fresh generation (§2.2.1), so the
/// dependent's worker sees it through its per-session reopen.
fn compile_unit(
    pool: &mut Pool,
    pass: &BuildPass<'_>,
    index: usize,
    args: &[String],
    current: ReadList,
    records: &mut FileStore,
    arena: &mut MappedStore,
) -> Result<(UnitOutcome, UnitRecord, (PathBuf, Key)), DriverError> {
    let unit = &pass.graph.units()[index];
    let sources = &pass.unit_sources[&index];
    let rlib = pass.out_dir.join(format!("lib{}.rlib", unit.name));
    let rmeta = rmeta_of(&rlib);
    let mut attempt = pass.plugin.as_ref().map(|path| path.display().to_string());
    let report = loop {
        let job = Job {
            args: args.to_vec(),
            sources: sources
                .iter()
                .map(|(path, key)| (path.clone(), *key))
                .collect(),
            outputs: vec![rlib.clone(), rmeta.clone()],
            plugin: attempt.clone(),
        };
        match pool.submit(&job)? {
            Outcome::Ok(report) => break report,
            Outcome::Fallback(reason) => {
                let Some(_) = attempt.take() else {
                    return Err(DriverError::Worker(
                        "a fallback fired without a plugin attempt".to_owned(),
                    ));
                };
                eprintln!("smelt-driver: {reason}; re-invoking without the backend (§2.4.5)");
            }
            Outcome::Err(message) => return Err(DriverError::Worker(message)),
        }
    };
    let output_path = report
        .outputs
        .iter()
        .find(|path| path.as_path() == rlib)
        .cloned()
        .ok_or_else(|| DriverError::Worker("a worker reported no outputs".to_owned()))?;
    let bytes = fs::read(&output_path)
        .map_err(|error| io_error(&format!("reading {}", output_path.display()), &error))?;
    let output_key = Key::of(&bytes);
    records.insert(output_key, Tag::Rlib.pack(false), &bytes)?;

    // The W08 ingest: the dependency's metadata joins the shared arena
    // under the rlib's path, and the next session's bridge serves it at
    // one memcpy (§2.3.4). Commit before returning: the dependent's job
    // opens the mapping fresh and must see this record.
    let rmeta_bytes = fs::read(&rmeta)
        .map_err(|error| io_error(&format!("reading {}", rmeta.display()), &error))?;
    let metadata_key_of_bytes = Key::of(&rmeta_bytes);
    arena
        .insert(metadata_key(&rlib), Tag::Metadata.pack(false), &rmeta_bytes)
        .map_err(DriverError::from)?;
    arena.commit().map_err(DriverError::from)?;
    arena.flush().map_err(DriverError::from)?;

    Ok((
        UnitOutcome {
            package: unit.package.clone(),
            name: unit.name.clone(),
            profile: unit.profile,
            rlib: output_path.clone(),
            output_key,
            rebuilt: true,
        },
        UnitRecord {
            package: unit.package.clone(),
            name: unit.name.clone(),
            unit_key: unit.key,
            // The record's read-list is the full input set the next
            // generation must match: the worker's served reads (source
            // group) plus this unit's deps/link/flags — the deps group
            // carries the metadata keys the bridge serves from the arena
            // (§3.6 invariant 1) — so explain() can decide the no-op path.
            read_list: current,
            outputs: vec![
                (output_path, output_key),
                (rmeta.clone(), metadata_key_of_bytes),
            ],
        },
        (rmeta, metadata_key_of_bytes),
    ))
}

/// Commit the new generation (§1.4 build step 6): the record, then the
/// certificate that points at it, in one store commit.
fn commit_generation(
    records: &mut FileStore,
    cert_key: &Key,
    certificate: Option<Certificate>,
    unit_records: &[UnitRecord],
) -> Result<u64, DriverError> {
    let record = GenerationRecord {
        units: unit_records.to_vec(),
    };
    let record_bytes = record.encode();
    let record_key = Key::of(&record_bytes);
    records.insert(record_key, Tag::Manifest.pack(false), &record_bytes)?;
    let certificate = Certificate {
        latest: record_key,
        prior: certificate.map(|cert| cert.latest),
    };
    records.insert(
        *cert_key,
        Tag::Certificate.pack(false),
        &certificate.encode(),
    )?;
    Ok(records.commit()?)
}

/// The recorded answer for `smelt why`: the units that reran, and the
/// groups that changed, from the two latest generations' read-lists
/// (§1.4: "Answers 'why did this rerun' from recorded reads, never by
/// guessing").
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store cannot open or the
/// certificate chain is broken.
pub fn run_why(root: &Path) -> Result<WhySummary, DriverError> {
    let smelt_dir = root.join("target/smelt");
    let mut records = open_records(&smelt_dir.join("records.cas"))?;
    let cert_key = generation_certificate_key(root);
    let certificate = load_certificate(&mut records, &cert_key)?.ok_or_else(|| {
        DriverError::Io("no generation has been committed yet; run `smelt build` first".to_owned())
    })?;
    let latest = load_record(&mut records, Some(certificate.latest))?
        .ok_or_else(|| DriverError::Io("the latest generation record is missing".to_owned()))?;
    let prior = load_record(&mut records, certificate.prior)?;

    let prior_by_unit: BTreeMap<Key, &UnitRecord> = prior
        .as_ref()
        .map(|record| {
            record
                .units
                .iter()
                .map(|unit| (unit.unit_key, unit))
                .collect()
        })
        .unwrap_or_default();
    let mut units = Vec::new();
    for unit in &latest.units {
        let (rebuilt, report) = match prior_by_unit.get(&unit.unit_key) {
            Some(record) => (
                record.read_list.key() != unit.read_list.key(),
                explain(&record.read_list, &unit.read_list),
            ),
            // A unit the prior generation never saw is a first build.
            None => (true, explain(&ReadList::new(), &unit.read_list)),
        };
        units.push(UnitWhy {
            package: unit.package.clone(),
            name: unit.name.clone(),
            unit_key: unit.unit_key,
            rebuilt,
            report,
        });
    }
    Ok(WhySummary { units })
}

/// The per-unit answer `smelt why` prints.
#[derive(Clone, Debug)]
pub struct UnitWhy {
    /// The package the unit belongs to.
    pub package: String,
    /// The lib target name (the unit's crate name).
    pub name: String,
    /// The unit's content key.
    pub unit_key: Key,
    /// Whether the unit's recorded answer changed (the rerun decision).
    pub rebuilt: bool,
    /// The group-by-group diff of its recorded reads.
    pub report: smelt_cas::WhyReport,
}

/// The summary `smelt why` prints.
#[derive(Clone, Debug)]
pub struct WhySummary {
    /// One entry per unit in the latest generation.
    pub units: Vec<UnitWhy>,
}

/// Read the fixture's lockfile and member manifests, ingest the unit graph
/// by content — never running cargo (§2.1).
fn ingest_fixture(root: &Path) -> Result<Graph, DriverError> {
    let lock_bytes = fs::read(root.join("Cargo.lock"))
        .map_err(|error| io_error("Cargo.lock is missing", &error))?;
    let lock =
        Lockfile::parse(&lock_bytes).map_err(|error| DriverError::Ingest(error.to_string()))?;
    let members = workspace_members(root)?;
    let mut manifests = Vec::new();
    for member in &members {
        let bytes = fs::read(root.join(member).join("Cargo.toml"))
            .map_err(|error| io_error(&format!("{member}/Cargo.toml is missing"), &error))?;
        let manifest =
            Manifest::parse(&bytes).map_err(|error| DriverError::Ingest(error.to_string()))?;
        manifests.push(manifest);
    }
    Graph::ingest(&lock, &manifests).map_err(|error| DriverError::Ingest(error.to_string()))
}

/// The workspace member list, read from the root manifest by content.
fn workspace_members(root: &Path) -> Result<Vec<String>, DriverError> {
    let bytes = fs::read(root.join("Cargo.toml"))
        .map_err(|error| io_error("the workspace manifest is missing", &error))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| DriverError::Ingest("the workspace manifest is not UTF-8".to_owned()))?;
    let parsed: toml::Table = toml::from_str(&text).map_err(|error| {
        DriverError::Ingest(format!("the workspace manifest failed to parse: {error}"))
    })?;
    let members = parsed
        .get("workspace")
        .and_then(toml::Value::as_table)
        .and_then(|table| table.get("members"))
        .and_then(toml::Value::as_array)
        .ok_or_else(|| DriverError::Ingest("the workspace declares no members".to_owned()))?;
    Ok(members
        .iter()
        .filter_map(toml::Value::as_str)
        .map(ToOwned::to_owned)
        .collect())
}

/// The workspace lib units in dependency order (a DFS post-order over the
/// unit graph's edges).
fn schedule(graph: &Graph) -> Vec<usize> {
    let units = graph.units();
    let mut order = Vec::new();
    let mut done = vec![false; units.len()];
    for &index in graph.workspace_units() {
        visit(units, index, &mut done, &mut order);
    }
    order.retain(|index| {
        units[*index].kind == TargetKind::Lib && units[*index].profile == Profile::Dev
    });
    order
}

fn visit(units: &[Unit], index: usize, done: &mut [bool], order: &mut Vec<usize>) {
    if done[index] {
        return;
    }
    done[index] = true;
    for &dep in &units[index].deps {
        visit(units, dep, done, order);
    }
    order.push(index);
}

/// A lib unit's default source root (slice 1: the cargo default layout).
fn unit_source_path(root: &Path, package: &str) -> PathBuf {
    root.join(package).join("src/lib.rs")
}

/// The rustc argv one unit compiles with (without `argv[0]`): the stock
/// LLVM fallback path, one rlib and one standalone `.rmeta` per unit
/// (§2.4.5; the W08 metadata ingest reads the second output into the arena).
fn rustc_args(unit: &Unit, deps: &[(String, PathBuf)], out_dir: &Path, root: &Path) -> Vec<String> {
    let mut args = vec![
        "--edition=2021".to_owned(),
        "--crate-name".to_owned(),
        unit.name.clone(),
        "--crate-type".to_owned(),
        "lib".to_owned(),
        "--emit=link,metadata".to_owned(),
        "--out-dir".to_owned(),
        out_dir.display().to_string(),
        "-Cdebuginfo=0".to_owned(),
        "-Copt-level=0".to_owned(),
        unit_source_path(root, &unit.package).display().to_string(),
    ];
    for (name, rlib) in deps {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", rlib.display()));
    }
    args
}

/// Open the mapped arena, recreating it when a previous session left it
/// torn (§3.6 invariant 5: recovery returns committed values or absence).
fn open_arena(path: &Path) -> Result<MappedStore, DriverError> {
    open_cas(path, MappedStore::open, MappedStore::create)
}

/// Open the records store, with the same torn-file recovery.
fn open_records(path: &Path) -> Result<FileStore, DriverError> {
    open_cas(path, FileStore::open, FileStore::create)
}

/// The shared open-or-recreate body for the two CAS file types.
fn open_cas<T: Store>(
    path: &Path,
    open: fn(&Path) -> Result<T, Error>,
    create: fn(&Path) -> Result<T, Error>,
) -> Result<T, DriverError> {
    if !path.exists() {
        return create(path).map_err(DriverError::from);
    }
    match open(path) {
        Ok(store) => Ok(store),
        Err(Error::Torn) => create(path).map_err(DriverError::from),
        Err(error) => Err(DriverError::from(error)),
    }
}

/// The certificate under `key`, if the root has one.
fn load_certificate(
    records: &mut FileStore,
    cert_key: &Key,
) -> Result<Option<Certificate>, DriverError> {
    match records.get(cert_key)? {
        Some((_, bytes)) => Ok(Some(Certificate::decode(&bytes)?)),
        None => Ok(None),
    }
}

/// The generation record under `key`, if there is one.
fn load_record(
    records: &mut FileStore,
    key: Option<Key>,
) -> Result<Option<GenerationRecord>, DriverError> {
    match key {
        Some(key) => match records.get(&key)? {
            Some((_, bytes)) => GenerationRecord::decode(&bytes).map(Some),
            None => Err(DriverError::Io(
                "the generation record its certificate points at is missing".to_owned(),
            )),
        },
        None => Ok(None),
    }
}

/// Locate the `-Zcodegen-backend` plugin beside the driver binary: the
/// workspace layout puts `libsmelt_codegen.so` where the other targets
/// land, so a build that produced the backend attempts it (§2.4.1).
fn plugin_beside(driver: &Path) -> Option<PathBuf> {
    let beside = driver
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!("{}smelt_codegen.so", std::env::consts::DLL_PREFIX));
    beside.is_file().then_some(beside)
}

/// Locate the `smelt-driver` binary: beside this process, then on `PATH`.
fn driver_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let beside = dir.join("smelt-driver");
        if beside.is_file() {
            return beside;
        }
    }
    PathBuf::from("smelt-driver")
}

/// The pinned toolchain's libdir, where the rustc private dylibs live
/// (`<sysroot>/lib`). One `rustc --print sysroot` query, cached: the plan's
/// pinned toolchain is the one `rustc` resolves to under rust-toolchain.toml.
fn sysroot_libdir() -> Option<PathBuf> {
    static LIBDIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    LIBDIR
        .get_or_init(|| {
            let output = Command::new("rustc")
                .arg("--print")
                .arg("sysroot")
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let sysroot = String::from_utf8(output.stdout).ok()?;
            let sysroot = PathBuf::from(sysroot.trim());
            let libdir = sysroot.join("lib");
            libdir.is_dir().then_some(libdir)
        })
        .clone()
}

/// `LD_LIBRARY_PATH` value that keeps any existing loader path in front.
fn loader_path(libdir: &Path) -> String {
    match std::env::var_os("LD_LIBRARY_PATH") {
        Some(existing) => format!("{}:{}", libdir.display(), existing.to_string_lossy()),
        None => libdir.display().to_string(),
    }
}
