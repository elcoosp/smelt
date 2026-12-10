//! The `smelt watch` command: §1.4's watch lifecycle — speculate-on-save
//! (§5 W30).
//!
//! > "**W30 · Speculate-on-save + txn abort · M · deps: W29, W14.**
//! >  Deliverables: idle-worker speculation of the edited item; newer save
//! >  cancels in-flight (CAS txn abort); command arrival finds FE done.
//! >  Acceptance: `m6_speculate.rs` — save-then-build latency shows FE
//! >  already complete; cancel leaves no partial state (INV-05)."
//!
//! §1.4 `smelt watch`, steps 2a–3, quoted from the plan:
//!
//! > "2. loop on events:
//! >       on save of file F:
//! >         a. generation++ ; map F → crate C (cached path→crate table).
//! >         b. SPECULATE: re-outline + re-parse + re-typeck + MIR-lower
//! >            the edited item of C on an idle worker, OFF the command's
//! >            path.
//! >         c. if a build/run command arrives, its front-end is already
//! >            done.
//! >  3. debounce/cancel: a newer save cancels in-flight speculation (CAS
//! >     txn abort)."
//!
//! The session wires the real seams those steps name. The cold start runs
//! the §1.4 build lifecycle (the real worker pool, the answer the watcher's
//! hot set and the cached path→crate table derive from); the real kernel
//! watcher (§2.1's inotify and, since W29, kqueue legs) delivers the saves;
//! each save bumps the in-RAM generation counter and maps through the
//! table (2a); the edited crate's front-end session runs on a real idle
//! `smelt-driver worker` process — `smelt_driver::speculate_unit`, the
//! stock FE attempt whose four stages are exactly the plan's "re-outline +
//! re-parse + re-typeck + MIR-lower" (2b). Its record commits into the
//! records store under the cas core's [`speculation_key`], and a build
//! arriving after completion serves it warm while one arriving early
//! computes its own front-end instead of waiting (2c). A newer save marks
//! the in-flight session superseded: when the worker's turn ends, the
//! record never stages — the §1.4 3 CAS txn abort, observed by absence in
//! the store (INV-05).
//!
//! The module also carries the loop's own replay: every save, settle, and
//! arrival the session actually walked is logged as a [`SpecOp`], and
//! [`WatchSession::oracle_replay`] drives the §3.7 core
//! (`smelt_cas::drive_speculate`) over that log — the real noun and the
//! oracle must agree on the contract (INV-07: the core is gate evidence
//! attached to the real noun). The cas module's planted controls
//! (`planted_stale_serve`, `planted_rebuild`) prove the checks have teeth;
//! `tests/m6_watch_speculate.rs` pins them beside the real loop.
//!
//! One boundary is honest here: the warm serve is the record-level hand-off
//! the plan's step 2c names — the arriving command's decision layer (the
//! scheduler's reuse gate, W14) does not yet consult the speculation
//! records when it schedules the build's own front-ends. The records the
//! session publishes are real, keyed, and verified; wiring them into the
//! scheduler's reuse decision is the next slice on this seam.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use smelt_cas::{
    Error as CasError, FileStore, SPECULATE_STEPS, SpecOp, SpecReport, Store, Tag, Watcher,
    speculation_key,
};
use smelt_driver::{BuildRequest, SpeculationOutcome, UnitOutcome, speculate_unit};

use crate::gc::LeaseGuard;

/// The records store the watch lifecycle publishes into: the same store
/// the build's generations and certificate live in (`crates/smelt-driver/
/// src/pool.rs`'s `records.cas`), so a build arriving probes the bytes the
/// watch session wrote.
#[must_use]
pub fn records_store_path(root: &Path) -> PathBuf {
    root.join("target/smelt/records.cas")
}

/// The label prefixing every speculation record's on-media magic.
const RECORD_MAGIC: &[u8; 4] = b"SMWV";

/// Every way the watch lifecycle can fail, naming the step.
#[derive(Debug)]
pub enum WatchError {
    /// The build lifecycle (ingest, worker, or storage) failed.
    Driver(String),
    /// The records store the speculation records publish into failed.
    Store(String),
    /// The store's bytes are torn or inconsistent — INV-05's class, the
    /// CLI's exit-3 contract (§2.1: "store corruption detected").
    Corruption(String),
    /// The watcher could not serve its seam.
    Watch(String),
    /// A filesystem path the lifecycle owns failed.
    Io(String),
    /// A save the cached path→crate table cannot map (§1.4 2a: the
    /// oracle's `UnmappedSave` rule at the real seam — reported, never
    /// guessed).
    Unmapped(PathBuf),
    /// The idle session the save started failed its compile.
    Speculation(String),
}

impl fmt::Display for WatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Driver(message) => write!(formatter, "the build lifecycle failed: {message}"),
            Self::Store(message) => write!(formatter, "the records store failed: {message}"),
            Self::Corruption(message) => write!(formatter, "store corruption: {message}"),
            Self::Watch(message) => write!(formatter, "the watcher failed: {message}"),
            Self::Io(message) => write!(formatter, "{message}"),
            Self::Unmapped(path) => write!(
                formatter,
                "the save {} is not in the cached path→crate table (§1.4 2a): \
                 no crate is guessed for it",
                path.display()
            ),
            Self::Speculation(message) => {
                write!(formatter, "the speculated front-end failed: {message}")
            }
        }
    }
}

impl std::error::Error for WatchError {}

impl WatchError {
    /// Whether the failure is store corruption (the §2.1 exit-3 class).
    #[must_use]
    pub fn is_corruption(&self) -> bool {
        matches!(self, Self::Corruption(_))
    }
}

impl From<CasError> for WatchError {
    fn from(error: CasError) -> Self {
        match error {
            // INV-05's class, mirroring `gc.rs`'s mapping: torn or
            // inconsistent bytes are corruption, the rest is store failure.
            CasError::Torn
            | CasError::Integrity
            | CasError::BadCrc
            | CasError::BadMagic
            | CasError::WrongBytes
            | CasError::Truncated => Self::Corruption(error.to_string()),
            other => Self::Store(other.to_string()),
        }
    }
}

impl From<smelt_driver::DriverError> for WatchError {
    fn from(error: smelt_driver::DriverError) -> Self {
        Self::Driver(error.to_string())
    }
}

impl From<crate::run::RunError> for WatchError {
    fn from(error: crate::run::RunError) -> Self {
        match error {
            crate::run::RunError::Driver(message) => Self::Driver(message),
            crate::run::RunError::Store(message) => Self::Store(message),
            crate::run::RunError::Watch(message) => Self::Watch(message),
            crate::run::RunError::Io(message) => Self::Io(message),
            // The cold start never links an image or walks a reload
            // cycle; those run-lifecycle steps cannot be the failure a
            // watch session surfaces.
            other => Self::Io(other.to_string()),
        }
    }
}

/// One save-event cycle's record: the paths the watcher named, the crate
/// the table mapped them to, the generation the saves bumped to, the
/// in-flight sessions the batch cancelled, and the stage count the idle
/// worker's front-end runs.
#[derive(Clone, Debug)]
pub struct SpecCycle {
    /// The paths the watcher delivered.
    pub changed: Vec<PathBuf>,
    /// The crate the table mapped the batch's first save to.
    pub package: Option<String>,
    /// The watcher generation after the batch's bumps (§1.4 2a).
    pub generation: u64,
    /// In-flight sessions this batch's saves cancelled (§1.4 3).
    pub cancelled: usize,
    /// The front-end stages one idle session runs (`SPECULATE_STEPS`).
    pub frontend_stages: u32,
}

/// One completed (or failed) idle session's turn, as `settle` reported it.
#[derive(Clone, Debug)]
pub struct SpecTurn {
    /// The crate the session speculated.
    pub package: String,
    /// The watcher generation the starting save ran at.
    pub generation: u64,
    /// Whether the front-end session finished and its record committed.
    pub completed: bool,
    /// The session's failure, when it did not finish (a save that broke
    /// the compile is reported, never silent).
    pub error: Option<String>,
    /// How many source reads the session's VFS recorded (INV-01
    /// evidence; zero on a failed session).
    pub reads_sources: usize,
    /// The outputs the session emitted (the FE attempt's `.rmeta`).
    pub outputs: Vec<PathBuf>,
}

/// Whether an arriving command's front-end for one edited crate is
/// already done (the §1.4 2c warm serve) or must be computed (§1.4 2b's
/// honest path).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServeOutcome {
    /// The crate's fresh speculation record is in the store: the
    /// front-end is already done.
    Warm,
    /// No fresh record: the build computes its own front-end (an
    /// unfinished or absent session is never served stale).
    Cold,
}

/// One arriving command's serve verdict, per edited crate.
#[derive(Clone, Debug)]
pub struct ServeReport {
    /// The verdict per crate speculation was ever started for.
    pub per_crate: BTreeMap<String, ServeOutcome>,
    /// How many crates served warm (§1.4 2c).
    pub warm_hits: usize,
    /// How many crates compute their own front-end (§1.4 2b).
    pub cold_frontends: usize,
    /// The generation each warm crate's record was served at.
    served_at: BTreeMap<String, u64>,
}

impl ServeReport {
    /// The generation of the record a warm serve handed over, for crates
    /// whose serve was warm.
    #[must_use]
    pub fn speculated_generation(&self, package: &str) -> Option<u64> {
        self.served_at.get(package).copied()
    }
}

/// The bytes of a speculation record: magic, version, the crate, the
/// generation, the FE session's outputs, and the source reads its VFS
/// recorded — the real evidence a warm hand-off serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeculationRecord {
    /// The package the record speculates.
    pub package: String,
    /// The watcher generation the starting save ran at.
    pub generation: u64,
    /// The paths the FE session emitted.
    pub outputs: Vec<PathBuf>,
    /// The source reads the session's VFS recorded, as raw 32-byte keys.
    pub source_reads: Vec<[u8; 32]>,
}

impl SpeculationRecord {
    /// Encode the record for the store.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(RECORD_MAGIC);
        out.extend_from_slice(&1_u32.to_le_bytes());
        let package_len = u32::try_from(self.package.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&package_len.to_le_bytes());
        out.extend_from_slice(self.package.as_bytes());
        out.extend_from_slice(&self.generation.to_le_bytes());
        let output_count = u32::try_from(self.outputs.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&output_count.to_le_bytes());
        for output in &self.outputs {
            let bytes = output.to_string_lossy().into_owned();
            let bytes_len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&bytes_len.to_le_bytes());
            out.extend_from_slice(bytes.as_bytes());
        }
        let read_count = u32::try_from(self.source_reads.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&read_count.to_le_bytes());
        for read in &self.source_reads {
            out.extend_from_slice(read);
        }
        out
    }

    /// Decode a record's bytes.
    ///
    /// # Errors
    ///
    /// Returns [`WatchError::Store`] when the bytes are not a record this
    /// module writes (a wrong magic or a truncated field).
    pub fn decode(bytes: &[u8]) -> Result<Self, WatchError> {
        let bad = |message: &'static str| {
            WatchError::Store(format!("the speculation record is unreadable: {message}"))
        };
        let mut cursor = 0_usize;
        let take = |cursor: &mut usize, len: usize, total: usize| -> Option<&[u8]> {
            if *cursor + len > total {
                return None;
            }
            let slice = &bytes[*cursor..*cursor + len];
            *cursor += len;
            Some(slice)
        };
        let Some(magic) = take(&mut cursor, 4, bytes.len()) else {
            return Err(bad("truncated before the magic"));
        };
        if magic != RECORD_MAGIC {
            return Err(bad("wrong magic"));
        }
        let Some(version) = take(&mut cursor, 4, bytes.len()) else {
            return Err(bad("truncated before the version"));
        };
        let version = u32::from_le_bytes(version.try_into().map_err(|_| bad("version"))?);
        if version != 1 {
            return Err(bad("unknown version"));
        }
        let Some(len_bytes) = take(&mut cursor, 4, bytes.len()) else {
            return Err(bad("truncated before the package length"));
        };
        let package_len =
            u32::from_le_bytes(len_bytes.try_into().map_err(|_| bad("package length"))?) as usize;
        let Some(package_bytes) = take(&mut cursor, package_len, bytes.len()) else {
            return Err(bad("truncated inside the package"));
        };
        let package = String::from_utf8(package_bytes.to_vec())
            .map_err(|_| bad("the package is not UTF-8"))?;
        let Some(gen_bytes) = take(&mut cursor, 8, bytes.len()) else {
            return Err(bad("truncated before the generation"));
        };
        let generation = u64::from_le_bytes(gen_bytes.try_into().map_err(|_| bad("generation"))?);
        let mut outputs = Vec::new();
        let Some(output_count_bytes) = take(&mut cursor, 4, bytes.len()) else {
            return Err(bad("truncated before the output count"));
        };
        let output_count = u32::from_le_bytes(
            output_count_bytes
                .try_into()
                .map_err(|_| bad("output count"))?,
        ) as usize;
        for _ in 0..output_count {
            let Some(len_bytes) = take(&mut cursor, 4, bytes.len()) else {
                return Err(bad("truncated inside the outputs"));
            };
            let len = u32::from_le_bytes(len_bytes.try_into().map_err(|_| bad("output length"))?)
                as usize;
            let Some(path_bytes) = take(&mut cursor, len, bytes.len()) else {
                return Err(bad("truncated inside an output path"));
            };
            outputs.push(PathBuf::from(
                String::from_utf8(path_bytes.to_vec())
                    .map_err(|_| bad("an output path is not UTF-8"))?,
            ));
        }
        let Some(read_count_bytes) = take(&mut cursor, 4, bytes.len()) else {
            return Err(bad("truncated before the read count"));
        };
        let read_count =
            u32::from_le_bytes(read_count_bytes.try_into().map_err(|_| bad("read count"))?)
                as usize;
        let mut source_reads = Vec::with_capacity(read_count);
        for _ in 0..read_count {
            let Some(read) = take(&mut cursor, 32, bytes.len()) else {
                return Err(bad("truncated inside the source reads"));
            };
            source_reads.push(read.try_into().map_err(|_| bad("a read key"))?);
        }
        Ok(Self {
            package,
            generation,
            outputs,
            source_reads,
        })
    }
}

/// What a speculation thread hands back when its turn ends.
type JoinOutcome = Result<SpeculationOutcome, String>;

/// One crate's in-flight idle session: the save generation that started
/// it, the channel its turn's outcome arrives on, and whether a newer
/// save superseded it — the txn abort — so its outcome is dropped at the
/// join and its record never stages. The thread itself is detached at
/// spawn: the channel is the join mechanism, and a session that died
/// closes the channel (reported, never waited on forever).
struct InFlight {
    generation: u64,
    receiver: std::sync::mpsc::Receiver<JoinOutcome>,
    superseded: bool,
}

/// One live `smelt watch` session: the watcher, the cached path→crate
/// table, the generation counter, the idle sessions, and the records
/// store the speculation records publish into.
pub struct WatchSession {
    root: PathBuf,
    units: Vec<UnitOutcome>,
    generation: u64,
    /// The cached path→crate table (§1.4 2a): the mapped source path →
    /// the package that owns it.
    owners: BTreeMap<PathBuf, String>,
    /// Each mapped package's oracle crate id: the position in the sorted
    /// package order, the id [`speculation_key`] and the oracle's owners
    /// table speak.
    crate_ids: BTreeMap<String, usize>,
    /// The oracle's `(file, crate)` table: the file index of each mapped
    /// source path, in sorted path order.
    oracle_owners: Vec<(usize, usize)>,
    /// The oracle file index of each mapped source path.
    file_ids: BTreeMap<PathBuf, usize>,
    watcher: Watcher,
    real_watch: bool,
    store: FileStore,
    in_flight: BTreeMap<String, InFlight>,
    /// Completed sessions' turns, in completion order.
    turns: Vec<SpecTurn>,
    /// Total sessions a newer save cancelled (§1.4 3).
    cancelled: usize,
    /// The saves the loop has started, per package: the crate's latest
    /// edit generation (the core's `crate_gen`).
    crate_generations: BTreeMap<String, u64>,
    /// The loop's op log, in walk order — the replay the oracle audits.
    ops: Vec<SpecOp>,
    lease: Option<LeaseGuard>,
}

impl WatchSession {
    /// The cold start (§1.4 watch step 1's precondition): run the build
    /// lifecycle once — the answer of record the watcher's hot set, the
    /// path→crate table, and the dependency artifacts derive from — arm
    /// the watcher over the source files, and open the records store.
    ///
    /// # Errors
    ///
    /// Returns [`WatchError`] naming the step that failed: the build
    /// lifecycle, the records store, or the watcher's start.
    pub fn start_at(root: &Path) -> Result<Self, WatchError> {
        let report = crate::run::drive_build(root)?;
        let mut owners = BTreeMap::new();
        for unit in &report.units {
            // The cargo-default layout the slice-1 ingest rules name
            // (`crates/smelt-driver/src/pool.rs`'s `unit_source_path`):
            // one lib unit per package, its source at `<pkg>/src/lib.rs`.
            let source = root.join(&unit.package).join("src/lib.rs");
            if source.is_file() {
                owners.insert(source, unit.package.clone());
            }
        }
        let packages: Vec<String> = owners.values().cloned().collect::<Vec<_>>();
        let packages = {
            let mut sorted = packages;
            sorted.sort();
            sorted.dedup();
            sorted
        };
        let crate_ids: BTreeMap<String, usize> = packages
            .iter()
            .enumerate()
            .map(|(id, package)| (package.clone(), id))
            .collect();
        let mut file_ids = BTreeMap::new();
        let mut oracle_owners = Vec::new();
        for (file_index, path) in owners.keys().enumerate() {
            let crate_id = crate_ids[&owners[path]];
            file_ids.insert(path.clone(), file_index);
            oracle_owners.push((file_index, crate_id));
        }

        let (watcher, real_watch) = watch_sources(root, &owners)?;
        let store = FileStore::open(&records_store_path(root)).map_err(WatchError::from)?;
        let mut session = Self {
            root: root.to_path_buf(),
            units: report.units,
            generation: 0,
            owners,
            crate_ids,
            oracle_owners,
            file_ids,
            watcher,
            real_watch,
            store,
            in_flight: BTreeMap::new(),
            turns: Vec::new(),
            cancelled: 0,
            crate_generations: BTreeMap::new(),
            ops: Vec::new(),
            lease: None,
        };
        // §2.2.6: the session leases its answer for the loop's whole
        // lifetime; the guard's drop (the session's end) removes the file.
        session.lease = crate::gc::LeaseGuard::hold_answer(root)
            .map_err(|error| WatchError::Io(error.to_string()))?;
        Ok(session)
    }

    /// The session's watcher generation (§1.4 2a: one bump per save
    /// event; zero before the first save).
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The cached path→crate table (§1.4 2a).
    #[must_use]
    pub fn owners(&self) -> &BTreeMap<PathBuf, String> {
        &self.owners
    }

    /// The oracle crate id of a mapped package — the id
    /// [`speculation_key`] speaks.
    ///
    /// # Errors
    ///
    /// Returns [`WatchError::Unmapped`] when the package is not in the
    /// session's table.
    pub fn crate_index(&self, package: &str) -> Result<usize, WatchError> {
        self.crate_ids
            .get(package)
            .copied()
            .ok_or_else(|| WatchError::Unmapped(PathBuf::from(format!("<package {package}>"))))
    }

    /// One §1.4 cycle: wait up to `timeout` for the watcher's saves, then
    /// per save bump the generation, map F → crate C through the cached
    /// table, cancel that crate's in-flight session (§1.4 3), and start
    /// the fresh speculation on a real idle worker (§1.4 2b, off the
    /// command path). Returns `None` when no save arrived (the idle turn).
    ///
    /// # Errors
    ///
    /// Returns [`WatchError::Unmapped`] for a save the table cannot map,
    /// [`WatchError::Watch`] for a watcher failure, and the store/lifecycle
    /// errors their steps name.
    pub fn poll_and_speculate(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<SpecCycle>, WatchError> {
        let changed = self
            .watcher
            .poll(timeout)
            .map_err(|error| WatchError::Watch(error.to_string()))?;
        if changed.is_empty() {
            return Ok(None);
        }
        let mut batch_cancelled = 0_usize;
        let mut edited: BTreeMap<String, u64> = BTreeMap::new();
        let mut first_package = None;
        for path in &changed {
            let Some(package) = self.owners.get(path).cloned() else {
                // §1.4 2a / the oracle's rule: an unmapped save is
                // reported, never guessed into a crate.
                return Err(WatchError::Unmapped(path.clone()));
            };
            // §1.4 2a: "generation++ ; map F → crate C".
            self.generation = self.generation.saturating_add(1);
            if first_package.is_none() {
                first_package = Some(package.clone());
            }
            self.crate_generations
                .insert(package.clone(), self.generation);
            self.ops.push(SpecOp::Save {
                file: self.file_ids[path],
            });
            if let Some(in_flight) = self.in_flight.get_mut(&package) {
                // §1.4 3: "a newer save cancels in-flight speculation (CAS
                // txn abort)" — the session is marked superseded; its
                // record never stages when the turn joins.
                in_flight.superseded = true;
                batch_cancelled += 1;
                self.cancelled += 1;
            }
            edited.insert(package, self.generation);
        }

        // §1.4 2b: start the idle sessions — one real worker process per
        // edited crate, off the command path (the thread owns the wait;
        // the channel is the join mechanism).
        for (package, generation) in edited {
            let request = self.speculation_request()?;
            let edited_package = package.clone();
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let outcome =
                    speculate_unit(&request, &edited_package).map_err(|error| error.to_string());
                let _ = sender.send(outcome);
            });
            self.in_flight.insert(
                package,
                InFlight {
                    generation,
                    receiver,
                    superseded: false,
                },
            );
        }

        Ok(Some(SpecCycle {
            changed,
            package: first_package,
            generation: self.generation,
            cancelled: batch_cancelled,
            frontend_stages: SPECULATE_STEPS,
        }))
    }

    /// The idle turn's end: join every in-flight session (up to
    /// `timeout` each), drop the superseded ones' outcomes — the txn
    /// abort, the record never staged — and publish the fresh ones'
    /// records under [`speculation_key`]. Returns the turns, in join
    /// order.
    ///
    /// # Errors
    ///
    /// Returns the store errors the publishes name; a session that
    /// outlives the timeout stays in flight (reported in
    /// [`Self::render`], never forgotten).
    pub fn settle(&mut self, timeout: Duration) -> Result<Vec<SpecTurn>, WatchError> {
        let mut joined: Vec<(String, JoinOutcome, u64, bool)> = Vec::new();
        let packages: Vec<String> = self.in_flight.keys().cloned().collect();
        for package in packages {
            let Some(in_flight) = self.in_flight.get_mut(&package) else {
                continue;
            };
            let outcome = match in_flight.receiver.recv_timeout(timeout) {
                Ok(outcome) => outcome,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    Err("the idle session's channel closed".to_owned())
                }
            };
            joined.push((package, outcome, in_flight.generation, in_flight.superseded));
        }
        let mut turns = Vec::new();
        let mut completed_any = false;
        for (package, outcome, generation, superseded) in joined {
            // The thread has sent its outcome through the channel, so
            // dropping the handle detaches an already-finishing thread.
            drop(self.in_flight.remove(&package));
            if superseded {
                // §1.4 3's txn abort: the superseded session's outcome is
                // dropped — no record, no partial state (INV-05). The
                // replay's cancel is logged at the save that caused it.
                continue;
            }
            match outcome {
                Ok(speculated) => {
                    let record = SpeculationRecord {
                        package: speculated.package.clone(),
                        generation,
                        outputs: speculated.outputs.clone(),
                        source_reads: speculated
                            .reads
                            .group(smelt_cas::Group::Source)
                            .iter()
                            .map(|key| *key.as_bytes())
                            .collect(),
                    };
                    let key = speculation_key(self.crate_index(&package)?, generation);
                    self.store
                        .insert(key, Tag::Metadata.pack(false), &record.encode())
                        .map_err(WatchError::from)?;
                    self.store.commit().map_err(WatchError::from)?;
                    let reads_sources = speculated.reads.group(smelt_cas::Group::Source).len();
                    let turn = SpecTurn {
                        package: speculated.package.clone(),
                        generation,
                        completed: true,
                        error: None,
                        reads_sources,
                        outputs: speculated.outputs,
                    };
                    self.turns.push(turn.clone());
                    turns.push(turn);
                    completed_any = true;
                }
                Err(message) => {
                    let turn = SpecTurn {
                        package,
                        generation,
                        completed: false,
                        error: Some(message),
                        reads_sources: 0,
                        outputs: Vec::new(),
                    };
                    self.turns.push(turn.clone());
                    turns.push(turn);
                }
            }
        }
        if completed_any {
            // The idle workers advanced their four stages (§1.4 2b): the
            // replay's clock advances with them.
            self.ops.push(SpecOp::Settle {
                steps: SPECULATE_STEPS,
            });
        }
        Ok(turns)
    }

    /// §1.4 2c: a build/run command arrives. Per crate speculation was
    /// ever started for, the crate's fresh record — the one at its latest
    /// save generation — is probed in the records store: present, the
    /// front-end is already done ([`ServeOutcome::Warm`]); absent, the
    /// build computes its own front-end ([`ServeOutcome::Cold`]). A stale
    /// session is never served: only the latest generation's record
    /// counts, exactly the core's `StaleServe` rule.
    ///
    /// # Errors
    ///
    /// Returns the store errors the probes name.
    pub fn build_arrives(&mut self) -> Result<ServeReport, WatchError> {
        self.ops.push(SpecOp::Build);
        let mut per_crate = BTreeMap::new();
        let mut served_at = BTreeMap::new();
        let mut warm_hits = 0_usize;
        let mut cold_frontends = 0_usize;
        let crates: Vec<(String, u64)> = self
            .crate_generations
            .iter()
            .map(|(package, generation)| (package.clone(), *generation))
            .collect();
        for (package, generation) in crates {
            let key = speculation_key(self.crate_index(&package)?, generation);
            let fresh = self.store.get(&key).map_err(WatchError::from)?;
            if fresh.is_some() {
                per_crate.insert(package.clone(), ServeOutcome::Warm);
                served_at.insert(package, generation);
                warm_hits += 1;
            } else {
                per_crate.insert(package, ServeOutcome::Cold);
                cold_frontends += 1;
            }
        }
        Ok(ServeReport {
            per_crate,
            warm_hits,
            cold_frontends,
            served_at,
        })
    }

    /// The real loop's op log replayed through the §3.7 oracle: the
    /// saves, settles, and arrivals the session actually walked, driven
    /// by `smelt_cas::drive_speculate` over the session's own
    /// path→crate table. Violations here mean the real loop and the core
    /// disagree on the §1.4 contract.
    #[must_use]
    pub fn oracle_replay(&self) -> SpecReport {
        smelt_cas::drive_speculate(&self.oracle_owners, &self.ops, true, true)
    }

    /// The report the command prints: the cold start's build answer, the
    /// watcher's state, and the speculation ledger.
    #[must_use]
    pub fn render(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        let _ = writeln!(text, "smelt watch {}", self.root.display());
        let _ = writeln!(text, "units:  {}", self.units.len());
        for unit in &self.units {
            let _ = writeln!(text, "{}", crate::build::unit_line(unit));
        }
        let _ = writeln!(
            text,
            "generation {} at the watcher (§1.4 2a)",
            self.generation
        );
        let _ = writeln!(
            text,
            "watch: {}",
            if self.real_watch {
                "the kernel backend watches the source files".to_owned()
            } else {
                "degraded: the kernel backend is unavailable, the §2.1 \
                 history-lost sweep owns the delta"
                    .to_owned()
            }
        );
        let _ = writeln!(
            text,
            "speculation: {} completed, {} cancelled (§1.4 3), {} in flight",
            self.turns.iter().filter(|turn| turn.completed).count(),
            self.cancelled,
            self.in_flight.len()
        );
        for turn in &self.turns {
            if turn.completed {
                let _ = writeln!(
                    text,
                    "  {}: gen {} front-end done ({} source reads recorded)",
                    turn.package, turn.generation, turn.reads_sources
                );
            } else {
                let _ = writeln!(
                    text,
                    "  {}: gen {} failed: {}",
                    turn.package,
                    turn.generation,
                    turn.error.as_deref().unwrap_or("unknown")
                );
            }
        }
        text
    }

    /// The build request the speculation sessions run under: the plain
    /// build lifecycle's shape (dev profile, the stock argv, the plugin
    /// auto-located), so the speculated front-end is the front-end a
    /// build would run.
    fn speculation_request(&self) -> Result<BuildRequest, WatchError> {
        Ok(BuildRequest {
            root: self.root.clone(),
            workers: crate::run::worker_count(),
            driver: Some(crate::run::driver_binary()?),
            plugin: None,
            flags: Vec::new(),
            profile: smelt_cas::Profile::Dev,
        })
    }
}

/// Run `smelt watch` over the working directory and render its report.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`WatchError`].
pub fn run() -> Result<String, WatchError> {
    let root = std::env::current_dir()
        .map_err(|error| WatchError::Io(format!("the working directory is unreadable: {error}")))?;
    run_at(&root)
}

/// Run `smelt watch` over an explicit root (the tests' entry, and the
/// example's): the cold start's session, rendered — the loop's
/// `poll_and_speculate`/`settle`/`build_arrives` turns are the session's
/// API, exactly the run lifecycle's pattern.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`WatchError`].
pub fn run_at(root: &Path) -> Result<String, WatchError> {
    WatchSession::start_at(root).map(|session| session.render())
}

/// The watcher over the session's hot set: every regular file under the
/// root (never `target/` — the build's own writes are not edits). The
/// hot set is the whole workspace, not just the mapped sources: a save
/// anywhere must surface, and the cached path→crate table then decides
/// what it maps to — a save the table cannot map is reported (§1.4 2a),
/// never guessed. A backend that cannot watch degrades to the §2.1
/// history-lost state instead of pretending.
fn watch_sources(
    root: &Path,
    owners: &BTreeMap<PathBuf, String>,
) -> Result<(Watcher, bool), WatchError> {
    let mut watcher = Watcher::new().map_err(|error| WatchError::Watch(error.to_string()))?;
    let files: Vec<PathBuf> = source_files(root).collect();
    let mut bound_all = !files.is_empty();
    for path in &files {
        if watcher.add(path).is_err() {
            bound_all = false;
        }
    }
    if bound_all && !owners.is_empty() {
        Ok((watcher, true))
    } else {
        watcher.mark_history_lost();
        Ok((watcher, false))
    }
}

/// The files the watcher registers: every regular file under the root,
/// `target/` excluded (the build's own writes are not edits). The
/// path→crate table — not this walk — decides which saves map to a
/// crate.
fn source_files(root: &Path) -> impl Iterator<Item = PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_none_or(|name| name != "target") {
                    walk(&path, out);
                }
            } else if path.is_file() {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    files.sort();
    files.into_iter()
}
