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
//! Slice scope (row M2, slice 1): the units are workspace lib targets with
//! default `src/lib.rs` roots and the stock LLVM backend (§2.4.5's fallback
//! path — "don't load the plugin"); the FE/CG two-phase scheduler
//! (§2.3.6), the `-Zcodegen-backend` plugin (§2.4), and release linking
//! (§2.5.6) are later slices of the same row.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use smelt_cas::{
    Error, FileStore, Graph, Group, Key, Lockfile, Manifest, MappedStore, Profile, ReadList, Store,
    Tag, TargetKind, Unit, explain,
};

use crate::proto::{Job, Outcome, Report, Request, read_outcome, write_request};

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

/// One spawned worker process: a persistent loop over its pipe pair.
struct WorkerProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// The persistent worker pool (§2.3.1): up to N processes, spawned on
/// demand, driven one job at a time, respawned on death.
pub struct Pool {
    driver: PathBuf,
    arena: PathBuf,
    slots: Vec<Option<WorkerProc>>,
    next: usize,
}

impl Pool {
    /// Reserve a pool of `count` workers over the shared arena. Processes
    /// spawn on the first job that reaches their slot, so an idle pool
    /// holds no arena mappings.
    #[must_use]
    pub fn new(driver: &Path, arena: &Path, count: usize) -> Self {
        Self {
            driver: driver.to_path_buf(),
            arena: arena.to_path_buf(),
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
    pub fn submit(&mut self, job: &Job) -> Result<Report, DriverError> {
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
                Ok(Outcome::Ok(report)) => Ok(report),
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
        Ok(WorkerProc {
            child,
            stdin,
            stdout: BufReader::new(stdout),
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
    let mut unit_sources: BTreeMap<usize, Vec<(PathBuf, Key)>> = BTreeMap::new();
    for &index in &lib_units {
        let unit = &graph.units()[index];
        let source_path = unit_source_path(&request.root, &unit.package);
        let bytes = fs::read(&source_path)
            .map_err(|error| io_error(&format!("reading {}", source_path.display()), &error))?;
        let key = Key::of(&bytes);
        if !arena.contains(&key)? {
            arena.insert(key, Tag::Blob.pack(false), &bytes)?;
        }
        unit_sources.insert(index, vec![(source_path, key)]);
    }
    arena.commit()?;
    arena.flush()?;

    // The decision layer is the cas read-list core: reconstruct what the
    // last generation recorded, then explain each unit against its current
    // inputs (§1.4 build step 1: "if cert==last_answer ... already built").
    let mut records = open_records(&records_path)?;
    let cert_key = generation_certificate_key(&request.root);
    let certificate = load_certificate(&mut records, &cert_key)?;
    let prior = load_record(&mut records, certificate.map(|cert| cert.latest))?;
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

    let mut outcomes: BTreeMap<usize, UnitOutcome> = BTreeMap::new();
    let mut unit_records: Vec<UnitRecord> = Vec::new();
    let driver = request.driver.clone().unwrap_or_else(driver_binary);
    let mut pool = Pool::new(&driver, &arena_path, request.workers.max(1));
    let mut already_built = prior.is_some();
    // One pass in dependency order (§1.4 build step 3, slice 1: serial
    // dispatch over the pool). Each unit's decision runs on the cas explain
    // core; a stale unit is submitted and harvested immediately so its
    // dependents' --extern edges bind to the fresh output.
    // One pass in dependency order (§1.4 build step 3, slice 1: serial
    // dispatch over the pool; the two-phase FE/CG scheduler is §2.3.6's
    // later slice). Each unit's decision (§1.4 step 1) runs on the cas
    // explain core against its current inputs; a stale unit is submitted
    // and harvested immediately so its dependents' --extern edges bind to
    // the fresh output.
    for &index in &lib_units {
        let unit = &graph.units()[index];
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
        let args = rustc_args(unit, &dep_pairs, &out_dir, &request.root);
        let mut joined_args = Vec::new();
        for arg in &args {
            joined_args.extend_from_slice(arg.as_bytes());
            joined_args.push(b'\n');
        }
        let flags_key = Key::domain("smelt flags 1", &[&joined_args]);
        let link_key = Key::domain("smelt link 1", &[unit.name.as_bytes()]);

        let mut current = ReadList::new();
        for (_, key) in &unit_sources[&index] {
            current.push(Group::Source, *key);
        }
        for key in &dep_keys {
            current.push(Group::Deps, *key);
        }
        current.push(Group::Link, link_key);
        current.push(Group::Flags, flags_key);

        let rlib = out_dir.join(format!("lib{}.rlib", unit.name));
        let reusable = prior_by_unit.get(&unit.key).is_some_and(|record| {
            explain(&record.read_list, &current).is_clean()
                && record.outputs.iter().any(|(path, key)| {
                    *path == rlib && fs::read(path).is_ok_and(|bytes| Key::of(&bytes) == *key)
                })
        });
        if reusable {
            let record = prior_by_unit[&unit.key];
            let (path, key) = record
                .outputs
                .iter()
                .find(|(path, _)| *path == rlib)
                .map(|(path, key)| (path.clone(), *key))
                .ok_or_else(|| DriverError::Io("a reusable unit lost its output".to_owned()))?;
            outcomes.insert(
                index,
                UnitOutcome {
                    package: unit.package.clone(),
                    name: unit.name.clone(),
                    profile: unit.profile,
                    rlib: path,
                    output_key: key,
                    rebuilt: false,
                },
            );
            unit_records.push(UnitRecord {
                package: unit.package.clone(),
                name: unit.name.clone(),
                unit_key: unit.key,
                read_list: current,
                outputs: vec![(rlib, key)],
            });
        } else {
            already_built = false;
            let report = pool.submit(&Job {
                args,
                sources: unit_sources[&index]
                    .iter()
                    .map(|(path, key)| (path.clone(), *key))
                    .collect(),
                outputs: vec![rlib.clone()],
            })?;
            let output_path = report
                .outputs
                .first()
                .cloned()
                .ok_or_else(|| DriverError::Io("a worker reported no outputs".to_owned()))?;
            let bytes = fs::read(&output_path)
                .map_err(|error| io_error(&format!("reading {}", output_path.display()), &error))?;
            let output_key = Key::of(&bytes);
            records.insert(output_key, Tag::Rlib.pack(false), &bytes)?;
            outcomes.insert(
                index,
                UnitOutcome {
                    package: unit.package.clone(),
                    name: unit.name.clone(),
                    profile: unit.profile,
                    rlib: output_path.clone(),
                    output_key,
                    rebuilt: true,
                },
            );
            unit_records.push(UnitRecord {
                package: unit.package.clone(),
                name: unit.name.clone(),
                unit_key: unit.key,
                // The record's read-list is the full input set the next
                // generation must match: the worker's served reads (source
                // group) plus this unit's deps/link/flags, so explain()
                // can decide the no-op path (§3.6 invariant 1).
                read_list: current,
                outputs: vec![(output_path, output_key)],
            });
        }
    }
    pool.shutdown()?;

    // Commit the new generation (§1.4 build step 6): the record, then the
    // certificate that points at it, in one store commit.
    let record = GenerationRecord {
        units: unit_records,
    };
    let record_bytes = record.encode();
    let record_key = Key::of(&record_bytes);
    records.insert(record_key, Tag::Manifest.pack(false), &record_bytes)?;
    let certificate = Certificate {
        latest: record_key,
        prior: certificate.map(|cert| cert.latest),
    };
    records.insert(
        cert_key,
        Tag::Certificate.pack(false),
        &certificate.encode(),
    )?;
    let generation = records.commit()?;
    records.flush()?;

    let units = lib_units
        .iter()
        .filter_map(|index| outcomes.get(index).cloned())
        .collect();
    Ok(BuildReport {
        generation,
        already_built,
        units,
    })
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
/// LLVM fallback path, one rlib per unit (§2.4.5).
fn rustc_args(unit: &Unit, deps: &[(String, PathBuf)], out_dir: &Path, root: &Path) -> Vec<String> {
    let mut args = vec![
        "--edition=2021".to_owned(),
        "--crate-name".to_owned(),
        unit.name.clone(),
        "--crate-type".to_owned(),
        "lib".to_owned(),
        "--emit=link".to_owned(),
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
