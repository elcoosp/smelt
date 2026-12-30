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
//! the dep-graph its predecessor saved. The FE/CG two-phase scheduler
//! (§2.3.6, W14) drives this module's dispatch — [`crate::sched`] owns the
//! node split, the per-slot deques, the jobserver cap, and the trace
//! audit; release linking (§2.5.6) stays the row's later slice.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use smelt_cas::{
    Class, Edition, Error, FileStore, Graph, Key, LockPackage, Lockfile, Manifest, MappedStore,
    Phase, Profile, ReadList, Store, Tag, TargetKind, Unit, explain,
};

use crate::build_script::{self, BuildScriptOutcome};
use crate::proc_macro::{self, ProcMacroOutcome};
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
    /// The records store failed, with its typed [`Error`] kept so the
    /// §2.1 exit-3 corruption class survives the driver edge instead of
    /// flattening into a string (`is_corruption`, INV-05).
    Store(Error),
}

impl DriverError {
    /// Whether the failure is store corruption: the §2.1 contract's exit-3
    /// class ("store corruption detected (never serve wrong bytes, INV-05)")
    /// reachable through the driver edge, classified by the store's own
    /// [`Error::is_corruption`].
    #[must_use]
    pub fn is_corruption(&self) -> bool {
        match self {
            Self::Store(error) => error.is_corruption(),
            Self::Io(_) | Self::Worker(_) | Self::Ingest(_) => false,
        }
    }
}

impl fmt::Display for DriverError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "driver I/O failed: {message}"),
            Self::Worker(message) => write!(formatter, "worker failed: {message}"),
            Self::Ingest(message) => write!(formatter, "ingestion failed: {message}"),
            Self::Store(error) => write!(formatter, "the records store failed: {error}"),
        }
    }
}

impl std::error::Error for DriverError {}

impl From<Error> for DriverError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

pub(crate) fn io_error(context: &str, error: &std::io::Error) -> DriverError {
    DriverError::Io(format!("{context}: {error}"))
}

/// What one unit's compile harvested: the outcome, the record the
/// generation keeps, and the unit's committed metadata pair (output rmeta
/// path and content key) when the unit carries one.
pub(crate) type HarvestedUnit = (UnitOutcome, UnitRecord, Option<(PathBuf, Key)>);

/// One spawned worker process: a persistent loop over its pipe pair. The
/// pipe's outcome side is drained by a dedicated reader thread
/// ([`Pool::spawn_worker`]) so the coordinator's dispatch loop never
/// blocks on one worker while another finishes.
struct WorkerProc {
    /// The process this slot spawned, when it owns one. A daemon-served
    /// worker (W108) is the daemon's child: shutting `socket` down ends it,
    /// and the daemon reaps it.
    child: Option<Child>,
    stdin: Box<dyn Write + Send>,
    /// The daemon connection's shutdown handle, when this slot is
    /// daemon-served. Dropping `stdin` alone leaves the reader's `dup` of
    /// the same socket open, so the daemon never sees the close.
    socket: Option<UnixStream>,
    /// Which spawn generation this process belongs to. Outcomes from a
    /// retired worker carry its epoch and are dropped — never attributed
    /// to the job that replaced it (§2.3.2: a dead worker's partial
    /// output is never visible).
    epoch: u64,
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
/// demand, driven one job at a time, respawned on death. Slots carry a
/// [`Class`] (§2.3.6: P-cores front FE, E-cores run CG — the class pins
/// the spawned worker's OS `QoS`, and the scheduler routes nodes by it).
pub struct Pool {
    driver: PathBuf,
    arena: PathBuf,
    /// The per-root RAM incremental directory every worker compiles with
    /// (§2.3.5, D-07); it rides the spawn env, not the job, so a worker's
    /// every session re-opens the same dep-graph store.
    incremental: PathBuf,
    /// Each slot's core class (§2.3.6): the first `ceil(n/2)` slots are
    /// P-class (FE-preferred), the rest E-class (CG, spawned under the
    /// platform's low-priority `QoS`).
    classes: Vec<Class>,
    slots: Vec<Option<WorkerProc>>,
    /// Whether the slot's live worker has already run a job. A plugin
    /// attempt must land on a process that has run none (§2.3.1: the
    /// first non-plugin session caches the default backend process-wide),
    /// so the scheduler retires a used worker before a plugin job — and an
    /// untouched prewarmed one is free to take it (W107).
    ran: Vec<bool>,
    /// Spawn generation per slot: bumped at every retire, matched against
    /// reader-thread reports so a dead worker's outcome is never served.
    epochs: Vec<u64>,
    /// Job serial per slot: the reader threads deliver outcomes in request
    /// order, and the coordinator pairs them against the job it sent.
    sender: Sender<(usize, u64, std::io::Result<Outcome>)>,
    receiver: mpsc::Receiver<(usize, u64, std::io::Result<Outcome>)>,
    reader: Vec<Option<JoinHandle<()>>>,
    /// Whether this pool already launched the root's daemon at shutdown;
    /// the explicit [`Pool::shutdown`] and the `Drop` that follows must
    /// not race two daemons (and two stack sizes) for one root.
    daemon_started: bool,
}

impl Pool {
    /// Reserve a pool of `count` workers over the shared arena. Processes
    /// spawn on the first job that reaches their slot, so an idle pool
    /// holds no arena mappings. The fallback records store (§2.4.5) is
    /// derived from the arena's directory, exactly as the workers will
    /// find it, and the incremental directory (§2.3.5) is the coordinator's
    /// per-root RAM store. Half the slots (rounded up) are P-class — the
    /// FE-preferred side §2.3.6 pins — and their spawned processes carry
    /// the default OS priority; the rest spawn at the E-class `QoS`.
    #[must_use]
    pub fn new(driver: &Path, arena: &Path, incremental: &Path, count: usize) -> Self {
        let count = count.max(1);
        // W38's shaping: every slot is P-class (all-P). The old split
        // (`count - count/2` P slots) left the E-class side idle on the
        // joint/no-plugin builds where every job is a front-end — a 2-core
        // box compiled one unit at a time (§5 Phase P8 W38: measured on
        // this 2-vCPU host, see `m8_small_host_shape.rs`'s INV-12 rows).
        // CG nodes keep the P fallback (the empty-preferred arm of the
        // scheduler's `place_ready`), the FE-on-E violation is
        // structurally impossible (there is no E class), and the QoS
        // pin's starvation rationale ("front-ends never starved by the
        // codegen side") loses to the idle-worker wall on a small host:
        // the §2.3.6 edge rules live in the scheduler, not in the slot
        // count.
        let fe_slots = count;
        let classes = (0..count)
            .map(|slot| if slot < fe_slots { Class::P } else { Class::E })
            .collect();
        let (sender, receiver) = mpsc::channel();
        Self {
            driver: driver.to_path_buf(),
            arena: arena.to_path_buf(),
            incremental: incremental.to_path_buf(),
            classes,
            slots: (0..count).map(|_| None).collect(),
            ran: vec![false; count],
            epochs: vec![0; count],
            sender,
            receiver,
            reader: (0..count).map(|_| None).collect(),
            daemon_started: false,
        }
    }

    /// The slot count.
    #[must_use]
    pub fn slots(&self) -> usize {
        self.classes.len()
    }

    /// Whether `slot` would host a session on a process that has run none
    /// yet: no live worker, or one prewarmed and never sent a job (W107).
    #[must_use]
    pub fn is_fresh(&self, slot: usize) -> bool {
        !self.ran[slot]
    }

    /// Each slot's core class (§2.3.6 `QoS` pin: FE runs on P, CG on E).
    #[must_use]
    pub fn classes(&self) -> &[Class] {
        &self.classes
    }

    /// Send one job to a slot without waiting for its outcome (the
    /// two-phase scheduler's dispatch edge). The worker spawns on the
    /// first job that reaches the slot; a write to a dead worker retires
    /// and respawns it once (§2.3.2) before the send is reported failed.
    ///
    /// # Panics
    ///
    /// Panics when `slot` is outside the pool's range, or when the slot's
    /// entry went missing right after the spawn filled it — the send loop
    /// fills the slot immediately, so the latter is an invariant breach.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Io`] when the pipes reject the request even
    /// after one respawn, and [`DriverError::Worker`] when a fresh spawn
    /// fails.
    pub fn send(&mut self, slot: usize, job: &Job) -> Result<(), DriverError> {
        for _ in 0..2 {
            if self.slots[slot].is_none() {
                self.spawn_worker(slot)?;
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
            self.ran[slot] = true;
            return Ok(());
        }
        Err(DriverError::Io(format!(
            "the worker at slot {slot} could not be respawned"
        )))
    }

    /// Take the next delivered outcome, dropping reports from retired
    /// workers (their epoch no longer matches). `timeout` bounds the wait;
    /// `None` means nothing deliverable arrived in it.
    pub fn poll(&mut self, timeout: Duration) -> Option<(usize, std::io::Result<Outcome>)> {
        loop {
            // Reports already queued: skip stale epochs without waiting.
            let mut stale = false;
            while let Ok((slot, epoch, outcome)) = self.receiver.try_recv() {
                if self.slots[slot].as_ref().is_some_and(|w| w.epoch == epoch) {
                    return Some((slot, outcome));
                }
                stale = true;
            }
            if stale {
                continue;
            }
            match self.receiver.recv_timeout(timeout) {
                Ok((slot, epoch, outcome)) => {
                    if self.slots[slot].as_ref().is_some_and(|w| w.epoch == epoch) {
                        return Some((slot, outcome));
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                    return None;
                }
            }
        }
    }

    /// Drain every live worker and collect the processes.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Io`] when a drain write fails.
    pub fn shutdown(&mut self) -> Result<(), DriverError> {
        let used = self.slots.iter().filter(|slot| slot.is_some()).count();
        for slot in 0..self.slots.len() {
            if let Some(mut worker) = self.slots[slot].take() {
                if write_request(&mut worker.stdin, &Request::Quit).is_ok() {
                    let _ = worker.stdin.flush();
                }
                end_worker(&mut worker);
            }
        }
        for handle in self.reader.drain(..).flatten() {
            let _ = handle.join();
        }
        // The build is over: leave the root a warm daemon behind for the
        // next invocation (W108). Only the CLI asks for one — it names
        // itself through `SMELT_DAEMON_BINARY` — so a library caller or a
        // test harness that drives the engine directly leaves no process
        // behind. The daemon settles in the background and this build
        // pays nothing for it.
        if std::env::var_os("SMELT_DAEMON_BINARY").is_some()
            && !self.daemon_started
            && !crate::daemon::socket_path(&self.arena).exists()
        {
            start_daemon(&self.driver, &self.arena, &self.incremental, used);
            self.daemon_started = true;
        }
        Ok(())
    }

    fn spawn_worker(&mut self, slot: usize) -> Result<(), DriverError> {
        let epoch = self.epochs[slot] + 1;
        self.epochs[slot] = epoch;
        let (worker, reader) = spawn_worker_process(
            &self.driver,
            &self.arena,
            &self.incremental,
            self.classes[slot],
            slot,
            epoch,
            self.sender.clone(),
        )?;
        self.reader[slot] = Some(reader);
        self.slots[slot] = Some(worker);
        self.ran[slot] = false;
        Ok(())
    }

    /// Spawn the worker processes the first dispatch is about to need
    /// (W107): every spawn pays the sysroot dylib load, so the dispatch
    /// loop's one-slot-at-a-time lazy spawn chained those loads. Spawning
    /// the wanted slots on their own threads overlaps them; a slot that
    /// already carries a worker is left alone, and the lazy path still
    /// covers a retired slot.
    ///
    /// # Errors
    ///
    /// Returns the first spawn failure in slot order.
    ///
    /// # Panics
    ///
    /// Panics when a spawn thread itself panicked (its join reports it);
    /// the spawn path returns its errors as values, so only a panic in
    /// [`Pool::prewarm`]'s own helper reaches this.
    pub fn prewarm(&mut self, wanted: usize) -> Result<(), DriverError> {
        let pending: Vec<usize> = (0..self.slots.len().min(wanted.max(1)))
            .filter(|&slot| self.slots[slot].is_none())
            .collect();
        if pending.len() < 2 {
            for slot in pending {
                self.spawn_worker(slot)?;
            }
            return Ok(());
        }
        let epochs: Vec<u64> = pending.iter().map(|&slot| self.epochs[slot] + 1).collect();
        let classes = self.classes.clone();
        let spawned: Vec<SpawnWave> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(pending.len());
            for (index, &slot) in pending.iter().enumerate() {
                let epoch = epochs[index];
                let class = classes[slot];
                let sender = self.sender.clone();
                let driver = &self.driver;
                let arena = &self.arena;
                let incremental = &self.incremental;
                handles.push(scope.spawn(move || {
                    (
                        slot,
                        epoch,
                        spawn_worker_process(
                            driver,
                            arena,
                            incremental,
                            class,
                            slot,
                            epoch,
                            sender,
                        ),
                    )
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("the worker spawn thread"))
                .collect()
        });
        for (slot, epoch, result) in spawned {
            let (worker, reader) = result?;
            self.epochs[slot] = epoch;
            self.reader[slot] = Some(reader);
            self.slots[slot] = Some(worker);
            self.ran[slot] = false;
        }
        Ok(())
    }

    pub(crate) fn retire(&mut self, slot: usize) {
        if let Some(mut worker) = self.slots[slot].take() {
            end_worker(&mut worker);
        }
        // The reader thread ends on the closed channel; joining it here
        // keeps a retired slot from leaving a handle `shutdown` would wait
        // on later.
        if let Some(handle) = self.reader[slot].take() {
            let _ = handle.join();
        }
        self.ran[slot] = false;
    }
}

/// One slot's prewarm result: the slot, its new epoch, and the worker the
/// spawn produced (or the error it failed with).
type SpawnWave = (
    usize,
    u64,
    Result<(WorkerProc, JoinHandle<()>), DriverError>,
);

/// End one worker: kill the process when this slot owns it (a
/// daemon-served worker ends when its socket closes and the daemon reaps
/// it).
fn end_worker(worker: &mut WorkerProc) {
    if let Some(child) = worker.child.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // The daemon relays this connection: a shutdown is the FIN that ends
    // its pump and lets the worker side exit.
    if let Some(socket) = worker.socket.as_ref() {
        let _ = socket.shutdown(std::net::Shutdown::Both);
    }
}

/// A daemon-served worker's handles: the request writer, the connection's
/// shutdown handle, and the outcome reader past the handshake.
type Attached = (
    Box<dyn Write + Send>,
    Option<UnixStream>,
    Box<dyn BufRead + Send>,
);

/// One attached worker's parts: the request writer, the process when this
/// slot owns one, the daemon connection's shutdown handle, and the reader.
type WorkerParts = (
    Box<dyn Write + Send>,
    Option<Child>,
    Option<UnixStream>,
    Box<dyn BufRead + Send>,
);

/// Spawn one `smelt-driver worker` process and take its pipes: the
/// request side and the outcome reader. The daemon's own pool and the
/// pool's direct path share this edge.
pub(crate) fn spawn_worker_child(
    driver: &Path,
    arena: &Path,
    incremental: &Path,
    class: Class,
) -> std::io::Result<(Child, ChildStdin, BufReader<ChildStdout>)> {
    let mut spawn = Command::new(driver);
    spawn
        .arg("worker")
        .env("SMELT_DRIVER_ARENA", arena)
        // §2.4.1 (D-03): the coordinator names the arena for the plugin
        // under `SMELT_CAS`, and the fallback records store beside it.
        .env("SMELT_CAS", arena)
        .env("SMELT_FALLBACKS", fallbacks_path(arena))
        // §2.3.5 (W09): the coordinator names the per-root RAM
        // incremental directory; every session re-opens its dep-graph.
        .env("SMELT_DRIVER_INCREMENTAL_DIR", incremental)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // §2.3.6 `QoS` classes: the E-class slot's process announces itself
    // and the worker loop drops its own priority (Linux nice +
    // `SCHED_BATCH`, macOS `pthread_set_qos_class_self_np`); the
    // P-class slot keeps the default so the front-ends it hosts are
    // never starved by the codegen side.
    if class == Class::E {
        spawn.env("SMELT_DRIVER_QOS", "utility");
    }
    // The rustc private crates are dynamic libraries in the sysroot;
    // the worker process finds them through the loader path.
    if let Some(libdir) = sysroot_libdir(arena) {
        // The rustc private crates are dynamic libraries in the
        // sysroot; the loader variable is per platform.
        #[cfg(target_os = "macos")]
        spawn.env(
            "DYLD_LIBRARY_PATH",
            loader_path("DYLD_LIBRARY_PATH", &libdir),
        );
        #[cfg(not(target_os = "macos"))]
        spawn.env("LD_LIBRARY_PATH", loader_path("LD_LIBRARY_PATH", &libdir));
    }
    let mut child = spawn.spawn()?;
    let Some(stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(std::io::Error::other("the worker's stdin was closed"));
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(std::io::Error::other("the worker's stdout was closed"));
    };
    Ok((child, stdin, BufReader::new(stdout)))
}

/// Start the root's worker daemon in the background: the CLI host when it
/// named itself (`SMELT_DAEMON_BINARY`), the driver otherwise. The daemon
/// warms a stack of never-used workers sized by this build's used slots
/// while the caller carries on, so the next invocation finds its parallel
/// demand ready (W108, W116).
fn start_daemon(driver: &Path, arena: &Path, incremental: &Path, slots: usize) {
    let socket = crate::daemon::socket_path(arena);
    if let Some(parent) = socket.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let host =
        std::env::var_os("SMELT_DAEMON_BINARY").map_or_else(|| driver.to_path_buf(), PathBuf::from);
    let mut start = Command::new(&host);
    start
        .arg("daemon")
        .arg(driver)
        .arg(arena)
        .arg(incremental)
        .arg(&socket)
        .arg(crate::daemon::pool_target(slots).to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The daemon host is this rustc-free binary; the loader path its
    // workers need is set when `spawn_worker_child` spawns them inside the
    // daemon, so the CLI never pays the `rustc --print sysroot` query here.
    // Detached: it outlives this invocation, and a losing racer exits on
    // its own bind failure.
    let _ = start.spawn();
}

/// How long the daemon's handshake may take before the pool decides the
/// socket is broken and spawns its own worker. A healthy daemon answers
/// immediately; a wedged one must never hang the build.
const DAEMON_ATTACH_TIMEOUT: Duration = Duration::from_secs(1);

/// The root's daemon connection, when one is already listening. A miss
/// returns `None` and the caller spawns a worker process itself: waiting
/// for a daemon to come up would charge a cold root for a stack it will
/// not use twice (the daemon starts when the build ends instead).
fn daemon_stream(arena: &Path) -> Option<UnixStream> {
    UnixStream::connect(crate::daemon::socket_path(arena)).ok()
}

/// Attach one worker to this slot: the daemon's hand-off when it is
/// reachable, the direct process spawn otherwise.
fn spawn_worker_process(
    driver: &Path,
    arena: &Path,
    incremental: &Path,
    class: Class,
    slot: usize,
    epoch: u64,
    sender: Sender<(usize, u64, std::io::Result<Outcome>)>,
) -> Result<(WorkerProc, JoinHandle<()>), DriverError> {
    let spawn_started = std::time::Instant::now();
    // The daemon's hand-off (W108): a socket whose handshake reads is the
    // worker. Anything less — no daemon, a daemon that lost its driver, a
    // connection that died mid-handshake — falls back to this pool's own
    // spawn, so the daemon is never a single point of failure.
    let mut attached: Option<Attached> = None;
    if let Some(stream) = daemon_stream(arena) {
        let _ = stream.set_read_timeout(Some(DAEMON_ATTACH_TIMEOUT));
        if let (Ok(answer), Ok(control)) = (stream.try_clone(), stream.try_clone()) {
            let mut buffered = BufReader::new(answer);
            if read_handshake(&mut buffered).is_ok() {
                let _ = stream.set_read_timeout(None);
                attached = Some((Box::new(stream), Some(control), Box::new(buffered)));
            }
        }
    }
    let (stdin, child, socket, mut buffered): WorkerParts =
        if let Some((stdin, socket, buffered)) = attached {
            (stdin, None, socket, buffered)
        } else {
            let (mut child, stdin, outcome) = spawn_worker_child(driver, arena, incremental, class)
                .map_err(|error| io_error("the worker process failed to spawn", &error))?;
            let mut buffered = Box::new(outcome) as Box<dyn BufRead + Send>;
            // §2.3.1: the protocol version is handshaken before the first
            // request, so a version mismatch fails at spawn, never mid-job.
            if let Err(error) = read_handshake(&mut buffered) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io_error("the worker's protocol version disagrees", &error));
            }
            (
                Box::new(stdin) as Box<dyn Write + Send>,
                Some(child),
                None,
                buffered,
            )
        };
    // The outcome side drains on its own thread: the coordinator's
    // dispatch loop never blocks behind one worker's session while
    // another slot's front-end is already done. The epoch tags every
    // report; a retired worker's reports are dropped by [`Pool::poll`].
    let handle = std::thread::spawn(move || {
        loop {
            match read_outcome(&mut buffered) {
                Ok(outcome) => {
                    if sender.send((slot, epoch, Ok(outcome))).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = sender.send((slot, epoch, Err(error)));
                    break;
                }
            }
        }
    });
    smelt_cas::stats::add_us(
        smelt_cas::stats::WORKER_SPAWN,
        smelt_cas::stats::elapsed_us(spawn_started.elapsed()),
    );
    smelt_cas::stats::bump(smelt_cas::stats::WORKER_SPAWN);
    Ok((
        WorkerProc {
            child,
            stdin,
            socket,
            epoch,
        },
        handle,
    ))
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
    /// # Panics
    ///
    /// Panics never: the length check above pins both slices at 32 bytes
    /// before the `try_into`s.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Io`] when the body is not 64 bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, DriverError> {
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
    // Key by the resolved checkout path: two spellings of one directory
    // (macOS's `/var` → `/private/var` symlink, a relative path) must reach
    // the same certificate, or a build and its reader disagree.
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    Key::domain("smelt generation 1", &[root.as_os_str().as_encoded_bytes()])
}

/// The committed generation certificate for a root (§2.1): the record keys
/// of the latest generation and the one it replaced. `smelt gc` reads this
/// for its checkout-answer roots (§2.2.6: "GC roots = union of live leases
/// and checkout answers"), and the acceptance tests assert superseded
/// generations against it.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store cannot open or a
/// certificate fails to decode.
pub fn generation_certificate(root: &Path) -> Result<Option<Certificate>, DriverError> {
    let smelt_dir = root.join("target/smelt");
    let records_path = smelt_dir.join("records.cas");
    if !records_path.exists() {
        return Ok(None);
    }
    let mut records = open_records(&records_path)?;
    load_certificate(&mut records, &generation_certificate_key(root))
}

/// The checkout answer of record (§2.2.6): the store's generation and the
/// committed certificate's latest record key — opened once against the
/// records store, never twice.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store cannot open or the
/// certificate fails to decode.
pub fn checkout_answer(root: &Path) -> Result<Option<(u64, smelt_cas::Key)>, DriverError> {
    let smelt_dir = root.join("target/smelt");
    let records_path = smelt_dir.join("records.cas");
    if !records_path.exists() {
        return Ok(None);
    }
    let mut records = open_records(&records_path)?;
    let Some(certificate) = load_certificate(&mut records, &generation_certificate_key(root))?
    else {
        return Ok(None);
    };
    Ok(Some((records.generation(), certificate.latest)))
}

/// The latest committed generation record for a root, if the root has one:
/// every recorded unit's key, read-list, and output keys. This is the same
/// record `smelt why` diffs, exposed whole for `smelt replay` (W63).
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store cannot open or the
/// certificate chain is broken.
pub fn latest_generation_record(root: &Path) -> Result<Option<GenerationRecord>, DriverError> {
    let smelt_dir = root.join("target/smelt");
    let records_path = smelt_dir.join("records.cas");
    if !records_path.exists() {
        return Ok(None);
    }
    let mut records = open_records(&records_path)?;
    let Some(certificate) = load_certificate(&mut records, &generation_certificate_key(root))?
    else {
        return Ok(None);
    };
    load_record(&mut records, Some(certificate.latest))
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
    /// The generation record key the committed certificate points at — the
    /// answer a command leases (§2.2.6) without re-opening the records store
    /// the build just committed to.
    pub answer_key: Key,
    /// The two-phase scheduler's observed run (§2.3.6, W14): every FE/CG
    /// node's window and class, with the edge audit over it.
    pub trace: crate::sched::SchedTrace,
    /// Whether the no-op path answered: stored reads match the current
    /// inputs and every output exists, so no worker was spawned.
    pub already_built: bool,
    /// One line per workspace lib unit, in schedule order.
    pub units: Vec<UnitOutcome>,
    /// The §3.2 build-script execution halves this build drove (W32): one
    /// entry per package whose `build.rs` ran (or reused from the CAS). The
    /// reader's key folds the `OUT_DIR` digest in; a reuse carries `ran =
    /// false`. Not serialized in the §2.1 JSON contract — the build command
    /// prints generation, units, and artifact paths.
    pub build_scripts: Vec<BuildScriptOutcome>,
    /// The §3.1 proc-macro honest host paths this build drove (W34): one
    /// entry per `[lib] proc-macro = true` crate the workspace carries. The
    /// dylib was compiled through a real worker (stock rustc) and keyed by
    /// content + the worker's recorded reads via `drive_sandbox`; a reuse
    /// carries `ran = false`. Not serialized in the §2.1 JSON contract.
    pub proc_macros: Vec<ProcMacroOutcome>,
    /// The build's phase breakdown (§5 W43): where the wall went — the
    /// store edges (open, commit, flush, compaction, flock waits), the
    /// content hashing, the reuse gates, the restore ladder, the metadata
    /// commits, the worker spawns, and the coordinator's own stages
    /// (ingest, schedule, generation commit). The INV-12 warm-path row
    /// records it beside the p50/p99.
    pub phases: Vec<smelt_cas::stats::PhaseRow>,
}

/// One unit's answer in a [`BuildReport`].
#[derive(Clone, Debug)]
pub struct UnitOutcome {
    /// The package the unit belongs to.
    pub package: String,
    /// The target name (the unit's crate name — a bin's dashes normalize
    /// to underscores, exactly as a lib's do).
    pub name: String,
    /// The profile the unit built under.
    pub profile: Profile,
    /// The unit's target kind: a lib's artifact of record is the rlib, a
    /// bin's is the extension-free executable (W37).
    pub kind: TargetKind,
    /// The primary output path (the rlib, or the executable for a bin).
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
    /// W46 completion: the build carries a STOCK-ARTIFACT DEMAND — a
    /// stock-artifact consumer follows the build, so every covered unit's
    /// wave-end resolution keeps its measured stock re-invocation (the
    /// artifact of record is the rlib, never the linked ingot). The `smelt
    /// test` flow sets this: its harness sessions compile the crates from
    /// real rlibs (`rustc --test --extern dep=<rlib>`), and an ingot-link
    /// artifact of record cannot serve that link. The run/build flows stay
    /// `false`: their covered closes are the feature (the dev image
    /// executes the linked ingots).
    pub stock_demand: bool,
    /// The profile axis the build compiles (§1.4: the unit DAG is
    /// `package × profile × target`; the ingest produces a lib unit per
    /// profile). The scheduler slices the graph to this profile's units.
    /// Dev by default — the W06 slice-1 behavior every prior caller gets.
    pub profile: Profile,
}

/// Fold one coordinator stage's wall into the breakdown row (§5 W43).
fn stage_row(stages: &mut Vec<smelt_cas::stats::PhaseRow>, name: &'static str, started: Instant) {
    stages.push(smelt_cas::stats::PhaseRow {
        phase: name,
        us: smelt_cas::stats::elapsed_us(started.elapsed()),
        bytes: 0,
        count: 1,
    });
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
    let mut session = BuildSession::begin(request)?;
    let report = session.build(request)?;
    session.shutdown()?;
    Ok(report)
}

/// The resident build session (§5 Phase P9 W45 — the driver's warm path).
/// The plan line this type lands:
///
/// > "the resident warm path reuses the open store + incremental
/// >  dep-graph across edits (no per-cycle re-open/re-materialize)"
///
/// The session opens the build layout, the two stores (the mapped content
/// arena, the records ledger) and the worker pool ONCE at
/// [`BuildSession::begin`]; every later [`BuildSession::build`] is a warm
/// cycle over the SAME open stores and the SAME live pool — no per-cycle
/// `FileStore`/`MappedStore` open (the 0.83 s structural walk at corpus
/// scale, the root cause the W45 instrumentation names), no per-cycle
/// worker spawn, and the incremental dep-graph a warm cycle's session
/// loads is the one a predecessor session in the SAME worker saved
/// (§2.3.5). The first `build` is the cold build (every unit compiles);
/// the later ones answer red-green over real inputs and dispatch only the
/// units the edit reddened (INV-04's granularity is the scheduler's own
/// reuse decision, not a probe knob).
///
/// The per-cycle phase breakdown rides the thread-local counters
/// ([`smelt_cas::stats`]) the same way it always has: a warm cycle's
/// snapshot shows `store_open` absent (nothing re-opened — the reuse IS
/// the ≈0), `worker_spawn` absent (the pool is alive), and the worker-side
/// rows (`vfs_materialize`, `session_wall`) the sessions reported.
pub struct BuildSession {
    /// The build's layout (the out dir, the two store paths).
    dirs: BuildDirs,
    /// The open content arena — held across cycles, never re-opened.
    arena: MappedStore,
    /// The open records ledger — held across cycles, never re-opened.
    records: FileStore,
    /// The live worker pool — spawned once, warm across cycles.
    pool: Pool,
    /// The CANONICAL build root (W50 NOUN C2a): a relative root is legal
    /// driver input (the xtask probe passes the CLI's `--warm-corpus-dir`
    /// argument through), and the §3.2 build-script spawn sets the
    /// script's cwd OUTSIDE the caller's tree — the registry cache's
    /// extracted tree `script_dir_of` resolves — so a relative path
    /// derived from the root resolves against the CHILD's cwd (the chdir
    /// precedes the exec) and refuses with ENOENT. The boundary
    /// normalizes the root ONCE at open; every path the build derives —
    /// the stores, the host bins, the `CC` shim env, the spawn cwd
    /// candidates — is absolute, whatever cwd the caller held.
    root: PathBuf,
    /// The covered path's resident ride state (§5 W55): the dev image the
    /// covered closes link into, held across warm cycles beside the pool
    /// (the W45 precedent — the worker pool stays alive, and now the
    /// bindings ride with it), plus the names the live image carries. A
    /// warm cycle's inherited covered units whose name is in the ride set
    /// neither re-open their evidence nor re-link their ingots: the cycle
    /// opens/links only the dirty unit.
    covered: crate::sched::CoveredCycle,
}

impl BuildSession {
    /// Open the resident session over one build root: the layout, the two
    /// stores, and the worker pool — each exactly once. The pool rides the
    /// `request` this open passes: later warm cycles ignore a request's
    /// `workers` (one pool per session; the probe passes the same request
    /// every cycle).
    ///
    /// # Errors
    ///
    /// Returns the layout's, the stores', and the pool's errors — the same
    /// edges [`run_build`] honors, moved here.
    pub fn begin(request: &BuildRequest) -> Result<Self, DriverError> {
        // The W50 boundary: the canonical root, resolved once. A caller
        // may hold any cwd; the build's derived paths must not depend on
        // it (the build-script spawn chdirs to the script's tree — see
        // the `root` field's doc).
        let mut request = request.clone();
        request.root = request
            .root
            .canonicalize()
            .map_err(|error| io_error("the build root failed to resolve", &error))?;
        let dirs = prepare_build_dirs(&request)?;
        let arena = open_arena(&dirs.arena_path)?;
        let records = open_records(&dirs.records_path)?;
        let incremental = incremental_root(&request.root);
        let driver = request.driver.clone().unwrap_or_else(driver_binary);
        let pool = Pool::new(
            &driver,
            &dirs.arena_path,
            &incremental,
            request.workers.max(1),
        );
        Ok(Self {
            dirs,
            arena,
            records,
            pool,
            root: request.root,
            covered: crate::sched::CoveredCycle::default(),
        })
    }

    /// One build cycle over the resident session. The cycle's flow is the
    /// coordinator's own (§1.4): ingest manifests, re-hash every source
    /// tree into the open arena (unchanged trees dedupe to their keys —
    /// the W43 no-change commit builds no segment), explain every unit
    /// against the recorded generation, dispatch ONLY the red units to the
    /// live pool, harvest, and commit. The stores and the pool are never
    /// re-opened and never re-spawned — that is the whole change.
    ///
    /// # Errors
    ///
    /// The same errors [`run_build`] returns, from the same edges.
    pub fn build(&mut self, request: &BuildRequest) -> Result<BuildReport, DriverError> {
        let BuildSession {
            dirs,
            arena,
            records,
            pool,
            root,
            covered,
        } = self;
        let root: &Path = root;
        let mut stages: Vec<smelt_cas::stats::PhaseRow> = Vec::new();
        let started = Instant::now();
        let mut fixture = ingest_fixture(root)?;
        stage_row(&mut stages, "ingest_manifests", started);

        // Ingest by content: every source is hashed into the shared arena, so
        // the workers never read a source from disk (§1.4 build step 2, §2.3.3).
        // W35: the ingest covers each package's full source tree (mods, `#[path]`,
        // `include_str!` resolve from the CAS); W36: a scheduled unit whose
        // package is not checkout-local resolves through the lock's pinned
        // registry rows against the local cargo registry cache.
        let slice = schedule(
            &fixture.graph,
            request.profile,
            fixture.root_package.as_deref(),
        );
        let ingest_started = Instant::now();
        let mut ingested = ingest_sources(&mut *arena, root, &mut fixture, &slice)?;
        stage_row(&mut stages, "ingest_sources", ingest_started);
        // §3.2 W32: graph ingestion recognizes a package's `build.rs` — discover
        // the build scripts the workspace carries and ingest each script into the
        // shared arena alongside the lib sources, so the worker that compiles a
        // script to a host binary serves it from the CAS, never the disk. One
        // plan per package (the lib reader's): the script runs once, and the
        // pre-pass folds its `OUT_DIR` env to every slice unit of the package
        // (W37: the package's bin units read the same `OUT_DIR` cargo serves).
        let lib_slice: Vec<usize> = slice
            .iter()
            .copied()
            .filter(|index| fixture.graph.units()[*index].kind == TargetKind::Lib)
            .collect();
        let build_script_plans =
            build_script::discover(root, fixture.graph.units(), &lib_slice, &mut *arena)?;
        // §3.1 W34/W42: graph ingestion recognizes every `[lib]
        // proc-macro = true` crate the closure carries (checkout-local or
        // registry-sourced) and the proc-macro packages leave the compiled
        // slice — see `proc_macro_slice`.
        let prepass_started = Instant::now();
        let discovery = proc_macro_slice(root, &fixture, &slice, &mut *arena)?;
        let (proc_macro_plans, build_slice) = (discovery.plans, discovery.build_slice);
        stage_row(&mut stages, "discover_prepass", prepass_started);
        let arena_stage = Instant::now();
        arena.commit()?;
        arena.flush()?;
        stage_row(&mut stages, "arena_ingest_flush", arena_stage);

        // The decision layer is the cas read-list core: reconstruct what the
        // last generation recorded, then explain each unit against its current
        // inputs (§1.4 build step 1: "if cert==last_answer ... already built").
        let cert_started = Instant::now();
        let cert_key = generation_certificate_key(root);
        let certificate = load_certificate(records, &cert_key)?;
        let prior = load_record(records, certificate.map(|cert| cert.latest))?;
        stage_row(&mut stages, "cert_load", cert_started);

        let driver = request.driver.clone().unwrap_or_else(driver_binary);
        let incremental = incremental_root(root);

        // §3.2 W32 + §3.1 W34: the two pre-passes — the build scripts' real
        // spawned processes (rerun-or-reuse, `OUT_DIR` → CAS) and the
        // proc-macro host dylibs (the expansion keys, the per-consumer
        // externs) — run between the ingest and the build pass; see
        // `run_prepasses`.
        let pre_passes = run_prepasses(
            &build_script_plans,
            &proc_macro_plans,
            &fixture.graph,
            &build_slice,
            &mut PrePassCtx {
                records: &mut *records,
                arena: &mut *arena,
                unit_sources: &mut ingested.files,
                root,
                arena_path: &dirs.arena_path,
                records_path: &dirs.records_path,
                driver: &driver,
                smelt_dir: &dirs.smelt_dir,
                incremental: &incremental,
                worker_count: request.workers,
                profile: request.profile,
            },
            &mut stages,
        )?;

        // W41: the crate-name collision map — two scheduled lib units under
        // one crate name disambiguate their artifacts with a stable per-unit
        // suffix (see `unit_disambiguators_of`).
        let unit_disambiguators = unit_disambiguators_of(&fixture.graph, &build_slice);

        let pass = BuildPass {
            request,
            graph: &fixture.graph,
            slice_units: &build_slice,
            unit_sources: &ingested.files,
            unit_primary: &ingested.primary,
            unit_env: &pre_passes.unit_env,
            unit_externs: &pre_passes.proc_macro_pass.unit_externs,
            unit_link_search: &pre_passes.proc_macro_pass.unit_link_search,
            macro_search_dirs: &pre_passes.proc_macro_pass.macro_search_dirs,
            unit_cfgs: &pre_passes.unit_cfgs,
            manifests: &fixture.manifest_of,
            unit_macro_reads: &pre_passes.proc_macro_pass.unit_macro_reads,
            out_dir: &dirs.out_dir,
            evidence_path: &fallbacks_path(&dirs.arena_path),
            prior_by_unit: prior_by_unit_of(prior.as_ref()),
            plugin: request.plugin.clone().or_else(|| plugin_beside(&driver)),
            unit_disambiguators: &unit_disambiguators,
        };
        let drive_started = Instant::now();
        let answer = drive_units(&pass, &mut *records, &mut *arena, &mut *pool, covered)?;
        stage_row(&mut stages, "drive_schedule", drive_started);
        let commit_started = Instant::now();
        let committed = commit_generation(records, &cert_key, certificate, &answer.unit_records)?;
        records.flush()?;
        stage_row(&mut stages, "generation_commit", commit_started);
        let report = Self::assemble_report(answer, committed, pre_passes, &build_slice, stages);
        crate::trace_file::emit(root, &report);
        Ok(report)
    }

    /// Fold the cycle's answer into the report the caller reads: the
    /// phase breakdown (the coordinator's rows plus the worker-side rows),
    /// the per-unit outcomes over the built slice, and the two pre-passes'
    /// outcomes. Extracted from [`BuildSession::build`] so the coordinator
    /// stays under the `too_many_lines` threshold (the allow-scan gate
    /// forbids inline allows).
    fn assemble_report(
        answer: BuildAnswer,
        committed: (u64, Key),
        pre_passes: PrePasses,
        built_slice: &[usize],
        stages: Vec<smelt_cas::stats::PhaseRow>,
    ) -> BuildReport {
        let (generation, answer_key) = committed;
        let phases = assemble_breakdown(&answer, stages);
        let units = built_slice
            .iter()
            .filter_map(|index| answer.outcomes.get(index).cloned())
            .collect();
        BuildReport {
            generation,
            answer_key,
            trace: answer.trace,
            already_built: answer.already_built,
            units,
            build_scripts: pre_passes.build_script_outcomes,
            proc_macros: pre_passes.proc_macro_pass.outcomes,
            phases,
        }
    }

    /// Shut the session down: drain every live worker and close the pool.
    /// The stores drop with the session — their bytes are committed and
    /// crash-safe per INV-05.
    ///
    /// # Errors
    ///
    /// Returns the pool's drain failure, when one occurs.
    pub fn shutdown(&mut self) -> Result<(), DriverError> {
        self.pool.shutdown()
    }
}

/// The breakdown row (§5 W43): the store edges' own counters, the
/// coordinator's stages, and the scheduler's session counts, in one list
/// the probe's INV-12 record renders. Extracted from [`run_build`] so the
/// coordinator stays under the `too_many_lines` threshold (the allow-scan
/// gate forbids inline allows).
fn assemble_breakdown(
    answer: &BuildAnswer,
    mut stages: Vec<smelt_cas::stats::PhaseRow>,
) -> Vec<smelt_cas::stats::PhaseRow> {
    let mut phases = smelt_cas::stats::snapshot();
    phases.append(&mut stages);
    // The sessions' own phase timings (§5 W45's per-cycle breakdown): the
    // worker-side rows ride the wire and land here, beside the
    // coordinator's phases — `vfs_materialize` names the per-session
    // RAM-arena materialization, `session_wall` the rustc session itself.
    // A row is pushed even when no session reported it (us 0, count 0) —
    // the per-cycle row reads absence and ≈0 alike as the honest zero.
    // W50 NOUN A adds the incremental load path's own rows: `fe_attempt`
    // (the front-end span the backend observed — the load, the parse, the
    // expansion, the re-typeck), `incr_save` (the dep-graph + query-cache
    // encode `tcx.finish()` holds), and `incr_publish` (the `-working`→
    // `-final` rename).
    for name in [
        "vfs_materialize",
        "session_wall",
        "fe_attempt",
        "fe_evidence",
        "prior_store_open",
        "retention_walk",
        "incr_save",
        "incr_publish",
        "evidence_retained",
        "evidence_derived",
    ] {
        let (us, count) = answer.worker_timings.get(name).copied().unwrap_or((0, 0));
        phases.push(smelt_cas::stats::PhaseRow {
            phase: name,
            us,
            bytes: 0,
            count,
        });
    }
    let count = |take: &dyn Fn(&crate::sched::SchedRun) -> bool| {
        answer.trace.runs.iter().filter(|run| take(run)).count() as u64
    };
    let fe_sessions =
        count(&|run: &crate::sched::SchedRun| run.dispatched && run.phase == Phase::Fe);
    let cg_reinvocations = count(&|run: &crate::sched::SchedRun| {
        run.dispatched && run.phase == Phase::Cg && !run.joint
    });
    let joint_sessions = count(&|run: &crate::sched::SchedRun| run.dispatched && run.joint);
    let units_reused = count(&|run: &crate::sched::SchedRun| run.reused());
    let session_walls = answer
        .trace
        .runs
        .iter()
        .filter(|run| run.dispatched)
        .map(|run| run.commit_us.saturating_sub(run.start_us))
        .sum::<u64>();
    for (phase, us, total) in [
        ("fe_sessions", 0, fe_sessions),
        ("cg_reinvocations", 0, cg_reinvocations),
        ("joint_sessions", 0, joint_sessions),
        ("units_reused", 0, units_reused),
        (
            "session_walls",
            session_walls,
            fe_sessions + cg_reinvocations + joint_sessions,
        ),
    ] {
        phases.push(smelt_cas::stats::PhaseRow {
            phase,
            us,
            bytes: 0,
            count: total,
        });
    }
    phases
}

/// The build's layout under `target/smelt/`: the build dir, the profile's
/// out dir, and the two store paths the engine opens. One out dir per
/// profile: the rlib file name carries no profile (`lib<name>.rlib`), so
/// dev and release builds of one root must not overwrite each other's
/// artifact of record (§1.4's profile axis). Extracted from [`run_build`]
/// so the coordinator stays under the `too_many_lines` threshold (the
/// allow-scan gate forbids inline allows).
struct BuildDirs {
    /// The build's `target/smelt` directory (the stores' parent).
    smelt_dir: PathBuf,
    /// The artifact of record's out dir (per-profile).
    out_dir: PathBuf,
    /// The content-addressed arena the workers serve sources from.
    arena_path: PathBuf,
    /// The records ledger the decision layer reads and writes.
    records_path: PathBuf,
}

/// Create the build's directories and derive its paths.
///
/// # Errors
///
/// Propagates the directory creation failures.
fn prepare_build_dirs(request: &BuildRequest) -> Result<BuildDirs, DriverError> {
    let smelt_dir = request.root.join("target/smelt");
    fs::create_dir_all(&smelt_dir).map_err(|error| io_error("the build dir failed", &error))?;
    let out_dir = smelt_dir.join(match request.profile {
        Profile::Dev => "out",
        Profile::Release => "out-release",
    });
    fs::create_dir_all(&out_dir).map_err(|error| io_error("the out dir failed", &error))?;
    Ok(BuildDirs {
        arena_path: smelt_dir.join("arena.cas"),
        records_path: smelt_dir.join("records.cas"),
        smelt_dir,
        out_dir,
    })
}

/// The §3 pre-passes' result: the build-script pass's per-reader env and
/// report outcomes, plus the proc-macro pass's externs, macro reads, and
/// outcomes — the pieces the build pass and the report fold in.
struct PrePasses {
    /// The per-reader env (`OUT_DIR` for a crate whose `build.rs` ran).
    unit_env: BTreeMap<usize, BTreeMap<String, String>>,
    /// W49: the script-emitted `--cfg` names per reader unit.
    unit_cfgs: BTreeMap<usize, Vec<String>>,
    /// One outcome per package whose `build.rs` ran (or reused).
    build_script_outcomes: Vec<BuildScriptOutcome>,
    /// The §3.1 W34 proc-macro host-path pass result.
    proc_macro_pass: ProcMacroPass,
}

/// The shared context the §3 pre-passes drive over: the CAS arena/records,
/// the per-unit source table the build-script pass extends, and the spawn
/// params both passes share. Grouped so [`run_prepasses`] stays under the
/// `too_many_arguments` threshold without an inline allow (the allow-scan
/// gate forbids those).
struct PrePassCtx<'a> {
    records: &'a mut FileStore,
    arena: &'a mut MappedStore,
    unit_sources: &'a mut BTreeMap<usize, Vec<(PathBuf, Key)>>,
    root: &'a Path,
    arena_path: &'a Path,
    records_path: &'a Path,
    driver: &'a Path,
    smelt_dir: &'a Path,
    incremental: &'a Path,
    worker_count: usize,
    profile: Profile,
}

/// Run the two §3 pre-passes over the ingested workspace. §3.2 W32: the
/// build-script execution — for each plan, decide rerun-or-reuse through
/// `smelt_cas::drive_rerun`, compile the `build.rs` to a host binary
/// through a real worker, spawn it as a real sandboxed process, parse its
/// `cargo:` directives, store the `OUT_DIR` contents in the CAS, and join
/// the `OUT_DIR` digest into the reader's sources and env; a reuse
/// (declarations unchanged) serves the cached `OUT_DIR` from the CAS
/// without re-spawning the script (see `run_build_scripts`). §3.1 W34:
/// the proc-macro host path — for each plan, decide reuse through
/// `smelt_cas::drive_sandbox`, compile the crate to a host proc-macro
/// dylib through a real worker (stock rustc — the §3.1 "falls back to
/// stock rustc" clause satisfied by construction), key the expansion by
/// content + the worker's recorded reads, and store the dylib in the CAS
/// under its sandbox result key; the dylib's path joins the consumer
/// crate's `--extern` table and the dylib's content key joins the
/// consumer's `Source` read-list group (§3.1 "every read ... becomes part
/// of the result's key"; see `run_proc_macros` for the per-plan execution
/// and the consumer fold). Extracted from [`run_build`] so the coordinator
/// stays under the `too_many_lines` threshold (the allow-scan gate forbids
/// inline allows).
///
/// # Errors
///
/// Propagates both pre-passes' execution and ledger failures.
fn run_prepasses(
    build_script_plans: &BTreeMap<usize, build_script::BuildScriptPlan>,
    proc_macro_plans: &BTreeMap<(String, String), proc_macro::ProcMacroPlan>,
    graph: &Graph,
    slice: &[usize],
    ctx: &mut PrePassCtx<'_>,
    stages: &mut Vec<smelt_cas::stats::PhaseRow>,
) -> Result<PrePasses, DriverError> {
    let build_script_started = Instant::now();
    let build_script_pass = run_build_scripts(
        build_script_plans,
        &mut BuildScriptCtx {
            records: ctx.records,
            arena: ctx.arena,
            unit_sources: ctx.unit_sources,
            graph,
            slice,
            root: ctx.root,
            arena_path: ctx.arena_path,
            records_path: ctx.records_path,
            driver: ctx.driver,
            smelt_dir: ctx.smelt_dir,
            incremental: ctx.incremental,
            worker_count: ctx.worker_count,
            profile: ctx.profile,
        },
    )?;
    stage_row(stages, "build_script_pass", build_script_started);
    let proc_macro_started = Instant::now();
    let proc_macro_pass = run_proc_macros(
        proc_macro_plans,
        &mut ProcMacroCtx {
            records: ctx.records,
            arena: ctx.arena,
            arena_path: ctx.arena_path,
            driver: ctx.driver,
            smelt_dir: ctx.smelt_dir,
            incremental: ctx.incremental,
            worker_count: ctx.worker_count,
            root: ctx.root,
            graph,
            slice,
        },
    )?;
    stage_row(stages, "proc_macro_pass", proc_macro_started);
    Ok(PrePasses {
        unit_env: build_script_pass.unit_env,
        unit_cfgs: build_script_pass.unit_cfgs,
        build_script_outcomes: build_script_pass.outcomes,
        proc_macro_pass,
    })
}

/// The per-unit extra `--extern` pairs a build pass folds into a consumer's
/// argv (crate name → dylib/rlib path). Factored out so the signature is not
/// a `clippy::type_complexity` eyesore at every site (mirrors
/// `build_script::NamedKeys`).
type ExternPairs = BTreeMap<usize, Vec<(String, PathBuf)>>;

/// W48: one macro's own dep-closure members as the consumer fold receives
/// them — (crate name, rlib path, rlib key) per member (see
/// [`proc_macro::ProcMacroRun::closure`]).
type ClosureExterns = Vec<(String, PathBuf, Key)>;

/// W48: the per-macro closure members keyed (package, version) — the
/// consumer fold propagates each macro's closure into its consumers'
/// compiles (the W41 edge rule keys every join by the resolved version).
type ClosuresByVersion = BTreeMap<(String, String), ClosureExterns>;

/// W48: the per-unit extra `-L dependency=` search dirs (the proc-macro
/// host's closure and dylib directories).
type LinkSearch = BTreeMap<usize, Vec<PathBuf>>;

/// The per-unit extra source reads (the proc-macro dylibs + the propagated
/// closure rlibs the compile reads).
type MacroReads = BTreeMap<usize, Vec<Key>>;

/// The §3.1 W34 proc-macro host-path pre-pass result: the per-consumer
/// `--extern` pairs and source read-list additions the build pass folds in,
/// plus the report-row outcomes.
struct ProcMacroPass {
    /// The per-consumer extra `--extern` pairs (crate name → host dylib path).
    unit_externs: ExternPairs,
    /// W48: the per-consumer extra `-L dependency=` search dirs — the
    /// proc-macro host's dep-closure directory a consumer whose macro
    /// carries a registry dep closure searches, so rustc resolves a
    /// closure member's own deps (and any member the explicit pairs
    /// cannot bind, e.g. a name the unit's own resolution claims) through
    /// the same artifacts of record.
    unit_link_search: BTreeMap<usize, Vec<PathBuf>>,
    /// The per-consumer extra source reads (the dylib content keys).
    unit_macro_reads: BTreeMap<usize, Vec<Key>>,
    /// One outcome per proc-macro crate the workspace carries.
    outcomes: Vec<ProcMacroOutcome>,
    /// W49: the macro dirs that join EVERY unit's `-L` search when the
    /// closure carries proc-macros at all (cargo's single-deps-dir
    /// semantics — the transitive metadata walk resolves through `-L`
    /// only). Empty when the closure carries none.
    macro_search_dirs: Vec<PathBuf>,
}

/// The shared context the §3.1 proc-macro pre-pass drives over: the CAS
/// arena/records the dylib lands in, the driver binary the worker spawns
/// from, the build/incremental dirs, the worker count, the checkout root
/// the §3.1 checkout-local keying identifies, and the scheduled lib
/// units a consumer is drawn from. Grouped so [`run_proc_macros`] stays
/// under the `too_many_arguments` threshold without an inline allow (the
/// allow-scan gate forbids those).
struct ProcMacroCtx<'a> {
    records: &'a mut FileStore,
    arena: &'a mut MappedStore,
    arena_path: &'a Path,
    driver: &'a Path,
    smelt_dir: &'a Path,
    incremental: &'a Path,
    worker_count: usize,
    root: &'a Path,
    graph: &'a Graph,
    slice: &'a [usize],
}

/// Run the §3.1 proc-macro host-path pre-pass: compile each proc-macro crate
/// to a host dylib through a real worker (or reuse it from the CAS when the
/// sandbox key holds), then fold each dylib into the consumer crate's
/// `--extern` table and `Source` read-list group. Extracted from `run_build`
/// so the coordinator stays under the `too_many_lines` threshold without an
/// inline allow (the allow-scan gate forbids those).
///
/// # Errors
///
/// Propagates the proc-macro execution and ledger failures.
fn run_proc_macros(
    plans: &BTreeMap<(String, String), proc_macro::ProcMacroPlan>,
    ctx: &mut ProcMacroCtx<'_>,
) -> Result<ProcMacroPass, DriverError> {
    // W42: the dylib table keys (package, version) — a registry closure
    // carrying two versions of one proc-macro package carries two host
    // dylibs, and the consumer fold binds each dep edge's OWN resolved
    // version (the W41 edge rule), never the first plan answering to the
    // name.
    let mut dylib_by_version: BTreeMap<(String, String), (PathBuf, Key, String)> = BTreeMap::new();
    // W48: each macro's own dep-closure members keyed (package, version) —
    // the consumer fold propagates them (explicit `--extern` pairs + the
    // closure's `-L` search dirs) into the consumer's compile.
    let mut closure_by_version: ClosuresByVersion = BTreeMap::new();
    let mut outcomes: Vec<ProcMacroOutcome> = Vec::new();
    // The checkout identity is derived once per build (§3.1 checkout-local
    // keying folds it into a manifest-reading macro's expansion key), not
    // once per plan: every proc-macro crate in this build shares the one
    // checkout.
    let checkout = proc_macro::checkout_key(ctx.root)?;
    // The in-build closure ledger (the per-macro closure dedup): one memo
    // per pre-pass keyed (package, version) — a member two macros share
    // compiles once per build, the first plan to miss every ledger (this
    // memo and the committed store prior) owning the real worker job, and
    // every later macro's plan serving from the memo.
    let mut ledger = proc_macro::ClosureLedger::new();
    for plan in plans.values() {
        let prior_record = proc_macro::load_prior(ctx.records, &plan.package, &plan.version)?;
        let mut exec = proc_macro::ProcMacroExec {
            arena_path: ctx.arena_path,
            driver: ctx.driver,
            smelt_dir: ctx.smelt_dir,
            incremental: ctx.incremental,
            worker_count: ctx.worker_count,
            checkout,
            // W47: the macro's dep closure carries its own prior ledger —
            // the reuse decision and the fresh records ride the same store
            // the macro prior rides.
            records: ctx.records,
        };
        let run = proc_macro::execute(
            plan,
            prior_record.as_ref(),
            &mut exec,
            ctx.arena,
            &mut ledger,
        )?;
        proc_macro::store_prior(ctx.records, &plan.package, &plan.version, &run.prior)?;
        dylib_by_version.insert(
            (plan.package.clone(), plan.version.clone()),
            (
                run.dylib_path.clone(),
                run.outcome.dylib,
                plan.crate_name.clone(),
            ),
        );
        closure_by_version.insert((plan.package.clone(), plan.version.clone()), run.closure);
        outcomes.push(run.outcome);
    }
    ctx.arena.commit()?;
    ctx.arena.flush()?;
    let host_dir = ctx.smelt_dir.join("proc-macro-host");
    let deps_dir = host_dir.join("deps");
    let (unit_externs, unit_link_search, unit_macro_reads) = fold_consumer_externs(
        &dylib_by_version,
        &closure_by_version,
        &[deps_dir.clone(), host_dir.clone()],
        ctx.graph,
        ctx.slice,
    );
    Ok(ProcMacroPass {
        unit_externs,
        unit_link_search,
        unit_macro_reads,
        outcomes,
        // W49: the macro dirs join EVERY unit's `-L` when the closure
        // carries proc-macros at all — cargo's single-deps-dir semantics.
        // The metadata walk resolves through `-L` search paths ONLY, and a
        // transitive consumer's load (serde_json loading `serde`'s rmeta,
        // whose re-exported derive macros carry `serde_derive`) needs the
        // host dirs even though it binds no macro itself. The `-L` dir is a
        // search hint, never a binding: a unit's externs and read-list keys
        // are unchanged, so no record keys move.
        macro_search_dirs: if dylib_by_version.is_empty() {
            Vec::new()
        } else {
            vec![host_dir.join("deps"), host_dir.clone()]
        },
    })
}

/// Fold each proc-macro dylib into the consumer crate's compile: the dylib's
/// path becomes an extra `--extern` pair (rustc binds the proc-macro crate
/// name to the host dylib), and the dylib's content key joins the consumer's
/// `Source` read-list group so the consumer's result key folds the macro it
/// expands (§3.1 "every read ... becomes part of the result's key"). A
/// consumer is any scheduled lib unit whose package declares the proc-macro
/// crate as a dependency: the graph's dep edges bind the dependency by its
/// resolved (package, version) (W41), so the join is the edge's OWN resolved
/// version — two versions of one proc-macro package never alias one dylib.
/// The `--extern` name is the crate name the dylib compiled under (the lib
/// target's name, dashes normalized — W36's name-keyed precedent), which is
/// exactly the name the consumer's source binds. W37: a bin unit consumes
/// its proc-macros through the same fold — its `--extern` table binds the
/// host dylib and its read-list folds the dylib's key.
///
/// W48 CONSUMER-SIDE PROPAGATION: the macro's own registry dep closure
/// reaches the consumer's compile too. The expansion's tokens may name a
/// crate the unit does not directly depend on (the macro generates
/// `::dep_one::...` calls), and — the `serde_derive` re-export shape the
/// recon named — a macro's METADATA records its own deps as non-private
/// when its lib re-exports their items (`pub use
/// serde_derive::Serialize`), so every consumer LOADING that macro's
/// metadata must resolve those crates again. rustc's transitive dep walk
/// resolves through the `-L` search paths ONLY (an explicit `--extern`
/// binds the direct edges and the consumer's own prelude — it never serves
/// a dep's metadata walk — the planted control's compile-fail detector
/// fires exactly there), so the closure's rlib directory AND the host
/// dylib directory join the consumer's `-L` search: the dylib dir serves a
/// macro's dep on another macro (`serde` → `serde_derive`), the deps dir
/// serves the closure rlibs and a member's own deps. A direct edge's
/// binding is its OWN resolved version (the W41 edge rule), so the
/// explicit-pair propagation fills only the names the unit does not
/// already bind — a member that is also a direct dep keeps the unit's own
/// resolution, never the macro's copy. Every propagated member's rlib key
/// joins the consumer's `Source` reads (§3.1): the compile reads the
/// metadata the closure compiled.
fn fold_consumer_externs(
    dylib_by_version: &BTreeMap<(String, String), (PathBuf, Key, String)>,
    closure_by_version: &ClosuresByVersion,
    link_dirs: &[PathBuf],
    graph: &Graph,
    slice: &[usize],
) -> (ExternPairs, LinkSearch, MacroReads) {
    let mut unit_externs: ExternPairs = BTreeMap::new();
    let mut unit_link_search: BTreeMap<usize, Vec<PathBuf>> = BTreeMap::new();
    let mut unit_macro_reads: BTreeMap<usize, Vec<Key>> = BTreeMap::new();
    for &index in slice {
        let unit = &graph.units()[index];
        // The names the unit's own resolution binds first: every direct
        // edge's dep name (the main path's rlib pairs and the proc-macro
        // dylib pairs both bind these — a name here is never propagated
        // over).
        let mut bound: std::collections::BTreeSet<String> = unit
            .deps
            .iter()
            .map(|dep| graph.units()[*dep].name.clone())
            .collect();
        for dep in &unit.deps {
            let dep_unit = &graph.units()[*dep];
            if let Some((dylib_path, dylib_key, crate_name)) =
                dylib_by_version.get(&(dep_unit.package.clone(), dep_unit.version.clone()))
            {
                let (name, path) = proc_macro::consumer_extern(crate_name, dylib_path);
                unit_externs.entry(index).or_default().push((name, path));
                unit_macro_reads.entry(index).or_default().push(*dylib_key);
                // W48: the macro's closure members propagate to the
                // consumer's compile — explicit `--extern` for every name
                // the unit's own resolution does not bind, the closure's
                // rlib directory as the `-L` search path beneath them.
                if let Some(members) =
                    closure_by_version.get(&(dep_unit.package.clone(), dep_unit.version.clone()))
                {
                    for (member_name, member_path, member_key) in members {
                        if bound.insert(member_name.clone()) {
                            unit_externs
                                .entry(index)
                                .or_default()
                                .push((member_name.clone(), member_path.clone()));
                            unit_macro_reads.entry(index).or_default().push(*member_key);
                        }
                    }
                    unit_link_search
                        .entry(index)
                        .or_default()
                        .extend(link_dirs.iter().cloned());
                }
            }
        }
    }
    (unit_externs, unit_link_search, unit_macro_reads)
}

/// The §3.2 W32 build-script pre-pass result: the per-reader env the build
/// pass folds in, plus the report-row outcomes.
struct BuildScriptPass {
    /// The per-reader env (`OUT_DIR` for a crate whose `build.rs` ran).
    unit_env: BTreeMap<usize, BTreeMap<String, String>>,
    /// W49: the script-emitted `--cfg` names per reader unit.
    unit_cfgs: BTreeMap<usize, Vec<String>>,
    /// One outcome per package whose `build.rs` ran (or reused).
    outcomes: Vec<BuildScriptOutcome>,
}

/// The shared context the §3.2 build-script pre-pass drives over: the CAS
/// arena/records, the per-unit source table it extends, the graph (for the
/// reader unit keys), and the spawn params. Grouped so [`run_build_scripts`]
/// stays under the `too_many_arguments` threshold without an inline allow.
struct BuildScriptCtx<'a> {
    records: &'a mut FileStore,
    arena: &'a mut MappedStore,
    unit_sources: &'a mut BTreeMap<usize, Vec<(PathBuf, Key)>>,
    graph: &'a Graph,
    /// The scheduled units (W37): the pre-pass folds each script's `OUT_DIR`
    /// env to every slice unit of the reader's package — the package's bin
    /// units read the same `OUT_DIR` cargo serves its bins.
    slice: &'a [usize],
    root: &'a Path,
    arena_path: &'a Path,
    records_path: &'a Path,
    driver: &'a Path,
    smelt_dir: &'a Path,
    incremental: &'a Path,
    worker_count: usize,
    profile: Profile,
}

/// Run the §3.2 build-script pre-pass: for each plan, decide rerun-or-reuse
/// through `drive_rerun`, compile the `build.rs` to a host binary through a
/// real worker, spawn it as a real sandboxed process, parse its `cargo:`
/// directives, store the `OUT_DIR` contents in the CAS, and join the
/// `OUT_DIR` digest into the reader's sources and env. Extracted from
/// `run_build` so the coordinator stays under the `too_many_lines` threshold.
///
/// # Errors
///
/// Propagates the build-script execution and ledger failures.
fn run_build_scripts(
    plans: &BTreeMap<usize, build_script::BuildScriptPlan>,
    ctx: &mut BuildScriptCtx<'_>,
) -> Result<BuildScriptPass, DriverError> {
    let mut unit_env: BTreeMap<usize, BTreeMap<String, String>> = BTreeMap::new();
    // W49: the script-emitted `--cfg` names per reader unit (and the
    // package's bins) — the argv fold the job builders apply.
    let mut unit_cfgs: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut outcomes: Vec<BuildScriptOutcome> = Vec::new();
    for plan in plans.values() {
        let reader_unit_key = ctx.graph.units()[plan.reader].key;
        let prior_record = build_script::load_prior(ctx.records, &plan.package)?;
        let exec = build_script::BuildScriptExec {
            root: ctx.root,
            arena_path: ctx.arena_path,
            records_path: ctx.records_path,
            driver: ctx.driver,
            smelt_dir: ctx.smelt_dir,
            incremental: ctx.incremental,
            worker_count: ctx.worker_count,
            profile: ctx.profile,
            cc: "cc",
        };
        let run = build_script::execute(
            plan,
            prior_record.as_ref(),
            &exec,
            ctx.arena,
            reader_unit_key,
        )?;
        build_script::store_prior(ctx.records, &plan.package, &run.prior)?;
        // The reader's extra sources (the OUT_DIR files at their canonical VFS
        // paths) and its per-job env (OUT_DIR) reach the lib compile through
        // the build pass, so the reader's read-list keys on the OUT_DIR
        // contents and `env!("OUT_DIR")`/`include!` resolve through the CAS.
        ctx.unit_sources
            .entry(plan.reader)
            .or_default()
            .extend(run.reader_sources.clone());
        unit_env.insert(plan.reader, run.reader_env.clone());
        unit_cfgs.insert(plan.reader, run.reader_cfgs.clone());
        // W37: the package's bin units read the same `OUT_DIR` cargo serves
        // its bins — the env and the OUT_DIR sources fold to every bin unit
        // of the reader's package, so a bin that emits `include!(concat!(
        // env!("OUT_DIR"), …))` resolves through the CAS exactly as its lib
        // does.
        for &index in ctx.slice {
            let unit = &ctx.graph.units()[index];
            if unit.kind == TargetKind::Bin && unit.package == plan.package {
                ctx.unit_sources
                    .entry(index)
                    .or_default()
                    .extend(run.reader_sources.clone());
                unit_env.insert(index, run.reader_env.clone());
                unit_cfgs.insert(index, run.reader_cfgs.clone());
            }
        }
        outcomes.push(run.outcome);
    }
    ctx.arena.commit()?;
    ctx.arena.flush()?;
    Ok(BuildScriptPass {
        unit_env,
        unit_cfgs,
        outcomes,
    })
}

/// The context one build pass drives units over: the request, the scheduled
/// unit slice, the prepared source tables, the output directory, and the
/// prior generation keyed by unit.
pub(crate) struct BuildPass<'a> {
    pub request: &'a BuildRequest,
    pub graph: &'a Graph,
    pub slice_units: &'a [usize],
    pub unit_sources: &'a BTreeMap<usize, Vec<(PathBuf, Key)>>,
    /// The primary source's canonical name per scheduled unit (W35): the
    /// argv's input path — the manifest's lib root (the `[lib] path`
    /// override, cargo's `src/lib.rs` default), spelled checkout-free.
    pub unit_primary: &'a BTreeMap<usize, PathBuf>,
    /// The §3.2 per-unit env (W32): a reader crate whose `build.rs` wrote
    /// `$OUT_DIR/gen.rs` compiles with `OUT_DIR` set to the canonical VFS
    /// path the generated file is served from. Empty for units without a
    /// build script.
    pub unit_env: &'a BTreeMap<usize, BTreeMap<String, String>>,
    /// The §3.1 per-unit extra `--extern` pairs (W34): a consumer crate that
    /// depends on a `[lib] proc-macro = true` crate binds the host proc-macro
    /// dylib's path here, so its compile resolves the macro through the
    /// CAS-keyed dylib. Empty for units without a proc-macro dependency.
    pub unit_externs: &'a ExternPairs,
    /// The W48 per-unit extra `-L dependency=` search dirs: the proc-macro
    /// host's dep-closure directory a consumer whose macro carries a
    /// registry dep closure searches (see [`ProcMacroPass::unit_link_search`]).
    pub unit_link_search: &'a BTreeMap<usize, Vec<PathBuf>>,
    /// W49: the macro dirs every unit's `-L` search carries when the
    /// closure holds proc-macros (the transitive metadata walk).
    pub macro_search_dirs: &'a [PathBuf],
    /// W49: the script-emitted `--cfg` names per unit — the registry
    /// build-script boundary's argv fold (`serde_json`'s `fast_arithmetic`).
    pub unit_cfgs: &'a BTreeMap<usize, Vec<String>>,
    /// W49: the ingested manifests — the declared-name map a renamed
    /// dependency's `--extern` binding spells (`memmap = { package =
    /// "memmap2" }` binds the key the CODE imports, never the crate name).
    pub manifests: &'a BTreeMap<String, Manifest>,
    /// The §3.1 per-unit extra source reads (W34): the content keys of the
    /// proc-macro dylibs a consumer depends on, folded into the consumer's
    /// `Source` read-list group so the consumer's result key folds the macro
    /// it expands (§3.1 "every read ... becomes part of the result's key").
    /// Empty for units without a proc-macro dependency.
    pub unit_macro_reads: &'a BTreeMap<usize, Vec<Key>>,
    pub out_dir: &'a Path,
    /// The plugin's evidence store (`SMELT_FALLBACKS`, beside the arena):
    /// the coverage telemetry the §5 W46 gate vouches — the covered-emit
    /// record, the identity derivation, and the ingot index the linked
    /// ingots read from. The driver opens it fresh per probe: the pool's
    /// sessions commit to it while the build runs.
    pub evidence_path: &'a Path,
    pub prior_by_unit: BTreeMap<Key, &'a UnitRecord>,
    /// The `-Zcodegen-backend` dylib each stale unit attempts (§2.4.1);
    /// `None` after a recorded fallback fired the stock re-invocation.
    pub plugin: Option<PathBuf>,
    /// W41: the artifact suffix per collided lib unit (`-<8 hex>`), keyed
    /// by graph index — two scheduled lib units under one crate name
    /// disambiguate their `-C metadata` and their output filenames with
    /// it; every other unit's map entry is absent (unsuffixed artifacts).
    pub unit_disambiguators: &'a BTreeMap<usize, String>,
}

/// What one build pass produced: the per-unit outcomes in the schedule's
/// index space, the records the new generation keeps, and whether the
/// no-op path answered (§1.4 build step 1).
pub(crate) struct BuildAnswer {
    pub outcomes: BTreeMap<usize, UnitOutcome>,
    pub unit_records: Vec<UnitRecord>,
    pub trace: crate::sched::SchedTrace,
    /// The sessions' own phase timings (§5 W45): `vfs_materialize` and
    /// `session_wall`, keyed by row name and summed `(µs, session count)`
    /// over the build's dispatched sessions. The breakdown row folds them
    /// in beside the coordinator's own phases.
    pub worker_timings: std::collections::BTreeMap<String, (u64, u64)>,
    pub already_built: bool,
}

/// The prior generation keyed by unit key; empty on a first build.
pub(crate) fn prior_by_unit_of(prior: Option<&GenerationRecord>) -> BTreeMap<Key, &UnitRecord> {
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

/// The §3.1 pre-pass's discovery answer: one plan per recognized proc-macro
/// crate keyed (package, version), plus the slice the scheduler compiles
/// with the proc-macro packages excluded.
struct ProcMacroDiscovery {
    /// One plan per recognized proc-macro crate, keyed (package, version).
    plans: BTreeMap<(String, String), proc_macro::ProcMacroPlan>,
    /// The scheduled lib units whose packages are NOT proc-macro crates —
    /// the units the main build pass compiles as rlibs.
    build_slice: Vec<usize>,
}

/// §3.1 W34/W42: graph ingestion recognizes every `[lib] proc-macro = true`
/// crate the closure carries — checkout-local members from the checkout
/// manifest, registry-sourced packages from the pinned cache tree the lock
/// resolves (`proc_macro::discover`) — ingesting each crate's source into
/// the shared arena, so the worker that compiles a crate to a host
/// proc-macro dylib serves it from the CAS, never the disk. The proc-macro
/// packages then leave the slice the scheduler compiles: the pre-pass owns
/// their compile, so no phantom rlib is emitted and the consumer's
/// `--extern` binds the host dylib alone. The plans key (package, version) —
/// a registry closure carrying two versions of one proc-macro package
/// excludes both resolved units, never a name guess. Extracted from
/// [`BuildSession::build`] so the coordinator stays under the
/// `too_many_lines` threshold (the allow-scan gate forbids inline allows).
fn proc_macro_slice(
    root: &Path,
    fixture: &Fixture,
    slice: &[usize],
    arena: &mut MappedStore,
) -> Result<ProcMacroDiscovery, DriverError> {
    let plans = proc_macro::discover(root, fixture.graph.units(), slice, &fixture.lock, arena)?;
    let proc_macro_packages: std::collections::BTreeSet<(String, String)> =
        plans.keys().cloned().collect();
    // W47: the pre-pass owns the macro crates' REGISTRY DEP CLOSURE too —
    // a closure member the pre-pass compiles (to the rlib the macro job
    // binds) leaves the scheduled slice, unless a scheduled unit outside
    // the macro closure consumes it (the mixed shape: the member serves
    // both the main pass and its own pre-pass copy, never aliased).
    let dep_packages: std::collections::BTreeSet<(String, String)> = plans
        .values()
        .flat_map(|plan| {
            plan.deps
                .iter()
                .map(|dep| (dep.package.clone(), dep.version.clone()))
        })
        .collect();
    let units = fixture.graph.units();
    let macro_only_dep: std::collections::BTreeSet<(String, String)> = dep_packages
        .iter()
        .filter(|(package, version)| {
            !slice.iter().any(|&index| {
                let unit = &units[index];
                let key = (unit.package.clone(), unit.version.clone());
                !proc_macro_packages.contains(&key)
                    && !dep_packages.contains(&key)
                    && unit.deps.iter().any(|&dep| {
                        units[dep].package == *package && units[dep].version == *version
                    })
            })
        })
        .cloned()
        .collect();
    let build_slice: Vec<usize> = slice
        .iter()
        .copied()
        .filter(|index| {
            let unit = &units[*index];
            let key = (unit.package.clone(), unit.version.clone());
            !proc_macro_packages.contains(&key) && !macro_only_dep.contains(&key)
        })
        .collect();
    Ok(ProcMacroDiscovery { plans, build_slice })
}

/// W41: the crate-name collision map — two scheduled lib units under one
/// crate name (semver-incompatible duplicates of one package, or two
/// dash-normalizing names) disambiguate their artifacts with a stable
/// per-unit suffix over (package, version, features). Every non-collided
/// unit stays unsuffixed, so no existing record moves. Extracted from
/// [`BuildSession::build`] so the coordinator stays under the
/// `too_many_lines` threshold (the allow-scan gate forbids inline allows).
fn unit_disambiguators_of(graph: &Graph, build_slice: &[usize]) -> BTreeMap<usize, String> {
    let mut name_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &index in build_slice
        .iter()
        .filter(|&&index| graph.units()[index].kind == TargetKind::Lib)
    {
        let unit = &graph.units()[index];
        *name_counts.entry(unit.name.as_str()).or_default() += 1;
    }
    let mut unit_disambiguators: BTreeMap<usize, String> = BTreeMap::new();
    for &index in build_slice.iter().filter(|&&index| {
        graph.units()[index].kind == TargetKind::Lib
            && name_counts
                .get(graph.units()[index].name.as_str())
                .copied()
                .unwrap_or_default()
                > 1
    }) {
        let unit = &graph.units()[index];
        let features = unit
            .features
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\u{1f}");
        let hash = smelt_cas::Key::domain(
            "smelt unit metadata 1",
            &[
                unit.package.as_bytes(),
                unit.version.as_bytes(),
                features.as_bytes(),
            ],
        );
        // The first four digest bytes spell the suffix — one hex pair per
        // byte, written straight from the slice (the format!-collect loop
        // the pedantic gate refused).
        let digest = hash.as_bytes();
        let hex = format!(
            "{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3]
        );
        unit_disambiguators.insert(index, format!("-{hex}"));
    }
    unit_disambiguators
}

/// Drive the pass over the pool through the two-phase FE/CG scheduler
/// (§2.3.6): FE of a unit gates on the metadata of each dependency, never
/// on its codegen, so a dependency's CG overlaps its dependent's FE. The
/// scheduling contract, the trace, and the audit live in [`crate::sched`];
/// this entry keeps the build engine's shape (§1.4 build step 3).
fn drive_units(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    arena: &mut MappedStore,
    pool: &mut Pool,
    covered: &mut crate::sched::CoveredCycle,
) -> Result<BuildAnswer, DriverError> {
    crate::sched::drive_two_phase(pass, records, arena, pool, covered)
}

/// The per-unit ingested sources (§1.4 build step 2): the file table every
/// session's VFS serves plus the primary source the argv names. W35 made
/// both multi-file: a unit's table covers its whole source tree, so `mod`
/// resolution, `#[path]`, and `include_str!` resolve from the CAS.
pub(crate) struct IngestedSources {
    /// Every ingested file per scheduled unit, canonical name → key.
    pub files: BTreeMap<usize, Vec<(PathBuf, Key)>>,
    /// The primary source's canonical name per scheduled unit — the argv's
    /// input path ([`rustc_args`] names it, never a checkout path).
    pub primary: BTreeMap<usize, PathBuf>,
}

/// Hash every scheduled unit's source tree into the shared arena and
/// return the per-unit tables (§1.4 build step 2). The tables' names are
/// the canonical VFS spellings, not the checkout's absolute paths — the
/// compile's path surface is checkout-free, which is what makes a compiled
/// record's bytes a function of content alone.
///
/// W35: a unit's tree is the whole source directory the manifest points
/// at (the lib root's parent, plus the cargo-default `src/` when the
/// override sits elsewhere), not one file — `mod foo;`, `#[path]`, and
/// `include_str!` resolve against the ingested table. W36: a unit whose
/// package is not checkout-local resolves its tree through the registry
/// half ([`build_script::decide_registry_source`]) against the local cargo
/// registry cache, recursively (its own registry deps are scheduled units
/// the lock's edges reach), refusing honestly when the cache lacks the
/// exact pinned version. A scheduled unit's source is either in the
/// checkout or a lock-pinned registry tree — anything else refuses, never
/// guesses. W37: the slice's bin units resolve their roots the same way
/// (the manifest's `[[bin]] path` override, cargo's `src/main.rs` autobin
/// default, cargo's `src/bin/<name>.rs` default), and each unit's tree
/// EXCLUDES the package's other target roots — a bin source is never a
/// read of the lib unit, so editing `src/main.rs` never invalidates the
/// lib (INV-04's unit granularity).
///
/// # Errors
///
/// Returns [`DriverError::Io`] for unreadable source trees,
/// [`DriverError::Ingest`] for a resolution the lock and the cache cannot
/// answer (naming the package and version), and propagates the arena's
/// insert failures.
pub(crate) fn ingest_sources(
    arena: &mut MappedStore,
    root: &Path,
    fixture: &mut Fixture,
    slice: &[usize],
) -> Result<IngestedSources, DriverError> {
    let mut files: BTreeMap<usize, Vec<(PathBuf, Key)>> = BTreeMap::new();
    let mut primary: BTreeMap<usize, PathBuf> = BTreeMap::new();
    for &index in slice {
        let source = resolve_source_root(root, index, fixture)?;
        let tree = ingest_tree(arena, &source, &source.skip)?;
        files.insert(index, tree);
        primary.insert(index, source.prefix.join(&source.root_path));
        // W36: a registry-resolved unit carries its resolved manifest's
        // facts — the true edition (the graph ingested the cargo 2015
        // default, no workspace byte names it) and the crate name cargo
        // compiles under (a package name's dashes normalize to
        // underscores: `find-msvc-tools` compiles as `find_msvc_tools`).
        // The read-list's `Flags` group covers the resolved edition (see
        // `assemble_current`) and the `Link` group the resolved name, so
        // a record compiled under one shape never serves a build of the
        // other. W37: a bin's target name normalizes the same way —
        // `tooled-bin` compiles as `tooled_bin`, and the executable rustc
        // emits is named after the crate name.
        let units = fixture.graph.units_mut();
        units[index].edition = source.edition;
        units[index].name = source.crate_name;
    }

    // W41: two scheduled LIB units under one crate name no longer refuse —
    // semver-incompatible duplicates of one package are a real closure
    // shape, and each unit's artifacts disambiguate by a stable per-unit
    // suffix (`-C metadata` + `-C extra-filename`, the W33 build-dep
    // precedent), so the `-L dependency` search never aliases them: every
    // consumer binds its dependency through an exact `--extern` path. Two
    // bin units under one crate name DO still collide (one executable
    // path) and refuse.
    let mut seen_exes: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for &index in slice
        .iter()
        .filter(|&&index| fixture.graph.units()[index].kind == TargetKind::Bin)
    {
        let unit = &fixture.graph.units()[index];
        if let Some((prior_package, prior_version)) =
            seen_exes.insert(unit.name.as_str(), (&unit.package, &unit.version))
        {
            return Err(DriverError::Ingest(format!(
                "the scheduled closure compiles two bin units under the crate name {} — \
                 {} {} and {} {} would emit one executable path; one binary name \
                 links per build",
                unit.name, prior_package, prior_version, unit.package, unit.version
            )));
        }
    }
    Ok(IngestedSources { files, primary })
}

/// Where one scheduled unit's source tree lives and what it is called in
/// the canonical VFS surface.
pub(crate) struct SourceRoot {
    /// The disk directory the tree walks from (the package's checkout dir
    /// or the registry cache's extracted tree).
    pub(crate) dir: PathBuf,
    /// The canonical name prefix every file files under (`<package>` for a
    /// checkout-local tree, `<package>-<version>` for a registry tree —
    /// the pin is part of the name, so two checkouts of one workspace
    /// serve identical path surfaces).
    pub(crate) prefix: PathBuf,
    /// The crate root's path relative to `dir` (the manifest's `[lib]`
    /// / `[[bin]]` path override, or cargo's default: `src/lib.rs`,
    /// `src/main.rs`, `src/bin/<name>.rs`).
    pub(crate) root_path: String,
    /// The unit's target kind: a lib's tree may also walk the
    /// cargo-default `src/` when its override sits elsewhere (W35); a
    /// bin's tree is its root's directory alone.
    pub(crate) kind: TargetKind,
    /// The package's OTHER target roots, relative to `dir` (W37): the
    /// exclusion set that keeps one unit's read-list free of another
    /// target's sources — a bin source is never a read of the lib unit,
    /// and vice versa. A skipped entry may be a file (`src/main.rs`) or a
    /// directory (`src/bin`, every file under it).
    pub(crate) skip: Vec<String>,
    /// The crate name the unit compiles under: unchanged for a
    /// checkout-local unit (the graph's own), the resolved manifest's lib
    /// name for a registry unit (dash-normalized where cargo normalizes).
    pub(crate) crate_name: String,
    /// The edition the resolved manifest declares, when a manifest was
    /// read at resolution time (W36's registry units; the graph already
    /// carries the workspace manifests' editions).
    pub(crate) edition: Edition,
}

/// The checkout-local half of [`resolve_source_root`]: the member and
/// vendored path-dep layout — the crate root comes from the member
/// manifest when the graph carries one, from the package's own manifest
/// when a vendored path dep declares it, and from the cargo defaults for a
/// bare source dir. The crate name and edition are the graph's own, with
/// W37's dash normalization (the crate name cargo compiles under:
/// `tooled-bin` compiles as `tooled_bin`, and rustc emits the executable
/// named after the crate name).
fn checkout_source_root(
    unit: &Unit,
    package_dir: PathBuf,
    fixture: &Fixture,
) -> Result<SourceRoot, DriverError> {
    let (root_path, skip) = if let Some(manifest) = fixture.manifest_of.get(&unit.package) {
        target_root_of(manifest, &unit.package, unit.kind, &unit.name)?
    } else {
        let manifest_path = package_dir.join("Cargo.toml");
        if manifest_path.is_file() {
            let bytes = fs::read(&manifest_path).map_err(|error| {
                io_error(&format!("reading {}", manifest_path.display()), &error)
            })?;
            let manifest =
                Manifest::parse(&bytes).map_err(|error| DriverError::Ingest(error.to_string()))?;
            target_root_of(&manifest, &unit.package, unit.kind, &unit.name)?
        } else {
            bare_root_of(unit.kind, &unit.name)
        }
    };
    let crate_name = unit.name.replace('-', "_");
    Ok(SourceRoot {
        dir: package_dir,
        prefix: PathBuf::from(&unit.package),
        root_path,
        kind: unit.kind,
        skip,
        crate_name,
        edition: unit.edition,
    })
}

/// Resolve where one scheduled unit's source tree lives: checkout-local
/// packages from the checkout (the manifest's target declaration when it
/// carries one), external packages through the lock's pinned registry row
/// against the local cargo registry cache (W36), anything else refused.
fn resolve_source_root(
    root: &Path,
    index: usize,
    fixture: &Fixture,
) -> Result<SourceRoot, DriverError> {
    let unit = &fixture.graph.units()[index];
    // W41: the declared-path map binds (package, version) to its checkout
    // tree first — the closure may carry two versions of one package, and
    // `root/<name>` cannot name both.
    if let Some(dir) = fixture
        .path_of
        .get(&(unit.package.clone(), unit.version.clone()))
    {
        return checkout_source_root(unit, dir.clone(), fixture);
    }
    let package_dir = root.join(&unit.package);
    if package_dir.is_dir() {
        return checkout_source_root(unit, package_dir, fixture);
    }
    if unit.kind == TargetKind::Bin {
        return Err(DriverError::Ingest(format!(
            "the scheduled bin unit {} {} resolves outside the checkout — a registry \
             bin target is a named W37+ boundary: the slice compiles checkout-local \
             bins only (the closure ruling names the boundary, it does not fake it)",
            unit.package, unit.version
        )));
    }
    let row = fixture
        .lock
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
        return Err(DriverError::Ingest(format!(
            "the scheduled unit {} {} resolves to a {} source the checkout does not \
             carry — a patched, git-, or path-resolved dep must be vendored into the \
             checkout (the registry half resolves the lock's registry rows)",
            unit.package,
            unit.version,
            row.source.as_deref().unwrap_or("path")
        )));
    }
    let cache = build_script::registry_cache_sources(&unit.package)?;
    let pinned = build_script::decide_registry_source(
        &unit.package,
        Some(&unit.version),
        &fixture.lock.packages,
        &cache,
    )?;
    // The cache tree must declare the package the lock pins — a
    // mis-extracted or renamed tree never compiles under a guessed name.
    let manifest_path = pinned.dir.join("Cargo.toml");
    let bytes = fs::read(&manifest_path)
        .map_err(|error| io_error(&format!("reading {}", manifest_path.display()), &error))?;
    let manifest =
        Manifest::parse(&bytes).map_err(|error| DriverError::Ingest(error.to_string()))?;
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
    // W49: the same implicit-lib sync the ingest's registry join carries —
    // this re-parse reads the tree fresh, and the lib name must see the
    // file-backed autolib the content-only parser omits.
    let mut manifest = manifest;
    sync_implicit_lib(&mut manifest, &pinned.dir);
    // One crate name per unit — by cargo's rule the crate name is the lib
    // target's name, and a package name's dashes normalize to underscores
    // (`find-msvc-tools` compiles as `find_msvc_tools`). A true rename (a
    // lib name unrelated to the resolved package) refuses: the slice
    // compiles name-keyed units only, never a guessed binding.
    let lib_name = lib_name_of(&manifest, &unit.package)?;
    if lib_name != unit.name && lib_name != unit.name.replace('-', "_") {
        return Err(DriverError::Ingest(format!(
            "the registry manifest {} names its lib {} but the lock resolves package {} \
             under {} — the slice compiles name-keyed units only",
            manifest_path.display(),
            lib_name,
            unit.package,
            unit.name
        )));
    }
    let lib_path = lib_path_of(&manifest, &unit.package)?;
    let (_, skip) = target_roots_of(&manifest, &unit.package, &lib_path)?;
    Ok(SourceRoot {
        dir: pinned.dir.clone(),
        prefix: PathBuf::from(format!("{}-{}", unit.package, unit.version)),
        root_path: lib_path,
        kind: TargetKind::Lib,
        skip,
        crate_name: lib_name.replace('-', "_"),
        edition: manifest.edition,
    })
}

/// A scheduled unit's crate root and exclusion set: the manifest's target
/// declaration for its kind (`[lib]`, the `[[bin]]` whose name matches the
/// unit's target name), or cargo's defaults. W37's exclusion set carries
/// the package's OTHER target roots — a lib source is never a read of a
/// bin unit and a bin source is never a read of the lib unit, so INV-04's
/// granularity survives the lib+bin package shape (editing `src/main.rs`
/// rebuilds the bin, never the lib).
fn target_root_of(
    manifest: &Manifest,
    package: &str,
    kind: TargetKind,
    target_name: &str,
) -> Result<(String, Vec<String>), DriverError> {
    let root_path = match kind {
        TargetKind::Lib => lib_path_of(manifest, package)?,
        TargetKind::Bin => {
            let spec = manifest
                .targets
                .iter()
                .find(|spec| spec.kind == TargetKind::Bin && spec.name == target_name)
                .ok_or_else(|| {
                    DriverError::Ingest(format!(
                        "manifest {package} declares no bin target named {target_name} — \
                         the graph's bin unit has no manifest row to resolve its root \
                         from"
                    ))
                })?;
            bin_root_of(package, target_name, spec.path.as_deref())?
        }
        // Test and bench targets are not scheduled in this slice.
        _ => {
            return Err(DriverError::Ingest(format!(
                "manifest {package}: target {target_name} is not a schedulable kind"
            )));
        }
    };
    let skip = target_roots_of(manifest, package, &root_path)?.1;
    Ok((root_path, skip))
}

/// Every target root a package's manifest declares (or cargo's defaults
/// for a bare source dir), as package-relative paths: the lib root plus
/// every bin root. The exclusion-set source for [`target_root_of`].
fn target_roots_of(
    manifest: &Manifest,
    package: &str,
    own_root: &str,
) -> Result<(String, Vec<String>), DriverError> {
    let mut roots = Vec::new();
    // W49: a bin-only package carries no lib target — the exclusion set is
    // the bins alone (a lib root that does not exist excludes nothing).
    if let Some(lib) = lib_root_of(manifest, package)? {
        roots.push(lib);
    }
    for spec in manifest
        .targets
        .iter()
        .filter(|spec| spec.kind == TargetKind::Bin)
    {
        roots.push(bin_root_of(package, &spec.name, spec.path.as_deref())?);
    }
    let skip: Vec<String> = roots
        .iter()
        .filter(|root| **root != own_root)
        .cloned()
        .collect();
    let mut skip = skip;
    skip.sort();
    skip.dedup();
    Ok((own_root.to_owned(), skip))
}

/// A manifest's lib root, when the manifest declares a lib target at all —
/// the exclusion-set half of [`lib_path_of`] (W49: a bin-only package's
/// manifest carries no lib, and a lib root that does not exist excludes
/// nothing).
fn lib_root_of(manifest: &Manifest, package: &str) -> Result<Option<String>, DriverError> {
    let Some(spec) = manifest
        .targets
        .iter()
        .find(|spec| spec.kind == smelt_cas::TargetKind::Lib)
    else {
        return Ok(None);
    };
    let Some(path) = &spec.path else {
        return Ok(Some("src/lib.rs".to_owned()));
    };
    let relative = Path::new(path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(DriverError::Ingest(format!(
            "manifest {package}: [lib] path {path:?} leaves the package tree — the \
             override must be a relative path inside the package"
        )));
    }
    Ok(Some(path.clone()))
}

/// A bin target's crate root: the declared `[[bin]] path` override, or
/// cargo's default for a declared bin — `src/bin/<name>.rs`. (The
/// `src/main.rs` autobin never reaches this default: the ingest appends
/// the autobin's spec with its path spelled, see [`ingest_fixture`].)
/// The override must stay inside the package (no `..` escapes).
fn bin_root_of(package: &str, name: &str, path: Option<&str>) -> Result<String, DriverError> {
    let Some(path) = path else {
        return Ok(format!("src/bin/{name}.rs"));
    };
    let relative = Path::new(path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(DriverError::Ingest(format!(
            "manifest {package}: [[bin]] {name} path {path:?} leaves the package tree — \
             the override must be a relative path inside the package"
        )));
    }
    Ok(path.to_owned())
}

/// The cargo-default roots for a package the checkout carries no manifest
/// of: the implicit lib (`src/lib.rs`) and the `src/main.rs` autobin. Both
/// are exclusion candidates for the other's tree; a root that names no
/// file skips nothing.
fn bare_root_of(kind: TargetKind, _target_name: &str) -> (String, Vec<String>) {
    let lib_root = "src/lib.rs".to_owned();
    match kind {
        TargetKind::Bin => ("src/main.rs".to_owned(), vec![lib_root]),
        _ => (lib_root.clone(), vec!["src/main.rs".to_owned()]),
    }
}

/// A manifest's lib root path: the declared `[lib] path` override, cargo's
/// `src/lib.rs` default otherwise. The override must stay inside the
/// package (no `..` escapes) — a module surface that leaves the tree is a
/// read the ingest never keyed.
fn lib_path_of(manifest: &Manifest, package: &str) -> Result<String, DriverError> {
    let spec = manifest
        .targets
        .iter()
        .find(|spec| spec.kind == smelt_cas::TargetKind::Lib)
        .ok_or_else(|| {
            DriverError::Ingest(format!(
                "manifest {package} declares no lib target — the slice schedules lib units"
            ))
        })?;
    let Some(path) = &spec.path else {
        return Ok("src/lib.rs".to_owned());
    };
    let relative = Path::new(path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(DriverError::Ingest(format!(
            "manifest {package}: [lib] path {path:?} leaves the package tree — the \
             override must be a relative path inside the package"
        )));
    }
    Ok(path.clone())
}

/// A manifest's lib target name (the crate name the unit compiles under).
fn lib_name_of(manifest: &Manifest, package: &str) -> Result<String, DriverError> {
    let spec = manifest
        .targets
        .iter()
        .find(|spec| spec.kind == smelt_cas::TargetKind::Lib)
        .ok_or_else(|| {
            DriverError::Ingest(format!(
                "manifest {package} declares no lib target — the slice schedules lib units"
            ))
        })?;
    Ok(spec.name.clone())
}

/// Ingest one source tree into the arena: every regular file under the
/// crate root's directory (plus the cargo-default `src/` for a lib whose
/// override sits elsewhere — W35's multi-file surface), under canonical
/// checkout-relative names. rustc resolves `mod foo;`, `#[path]`, and
/// `include_str!` against the ingested table — a read outside the tree is
/// a compile error the VFS reports honestly, never a disk read. W37: the
/// package's other target roots (`skip`) never enter the table — a unit's
/// read-list covers its own crate, not its sibling targets'.
/// `pub(crate)` since W47: the macro pre-pass ingests a proc-macro crate's
/// (and its registry dep closure's) full tree through this same surface.
pub(crate) fn ingest_tree(
    arena: &mut MappedStore,
    source: &SourceRoot,
    skip: &[String],
) -> Result<Vec<(PathBuf, Key)>, DriverError> {
    let root_dir = Path::new(&source.root_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut dirs = vec![root_dir.clone()];
    if source.kind == TargetKind::Lib && root_dir != Path::new("src") {
        dirs.push(PathBuf::from("src"));
    }
    let mut files = Vec::new();
    for dir in dirs {
        let walk_root = source.dir.join(&dir);
        if !walk_root.is_dir() {
            continue;
        }
        for relative in walk_source_dir(&walk_root, Path::new(""))? {
            let within_package = dir.join(&relative);
            if is_skipped(&within_package, skip) {
                continue;
            }
            let disk_path = walk_root.join(&relative);
            let bytes = fs::read(&disk_path)
                .map_err(|error| io_error(&format!("reading {}", disk_path.display()), &error))?;
            let key = Key::of(&bytes);
            if !arena.contains(&key)? {
                arena.insert(key, Tag::Blob.pack(false), &bytes)?;
            }
            files.push((source.prefix.join(&within_package), key));
        }
    }
    Ok(files)
}

/// Whether a walked file's package-relative path sits under one of the
/// skipped target roots: the path IS the root (the sibling target's crate
/// file) or it lives under it (the sibling's mod tree, a `src/bin`
/// subtree). `Path::starts_with` compares components, so `src/main.rs.bak`
/// never matches `src/main.rs`.
fn is_skipped(path: &Path, skip: &[String]) -> bool {
    skip.iter().any(|root| path.starts_with(root))
}

/// Every regular file under `dir`, as paths relative to it composed with
/// `prefix`, in sorted order — a deterministic walk so the ingested
/// table's shape never depends on the filesystem's enumeration order.
fn walk_source_dir(dir: &Path, prefix: &Path) -> Result<Vec<PathBuf>, DriverError> {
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
        for inner in walk_source_dir(&path, &relative)? {
            files.push(inner);
        }
    }
    files.sort();
    Ok(files)
}

/// The outcome and record a reusable unit carries into the new generation:
/// the prior output, verified by content, re-wrapped (§1.4 build step 1).
/// The record keeps the unit's full output list — the rlib it verified and
/// the `.rmeta` whose record the arena still carries — so the dependents'
/// `deps` group folds the metadata key across generations (W08).
pub(crate) fn reused_outcome(
    record: &UnitRecord,
    artifact: &Path,
    rmeta: &Path,
    unit: &Unit,
    current: ReadList,
) -> Result<HarvestedUnit, DriverError> {
    let (path, key) = record
        .outputs
        .iter()
        .find(|(path, _)| path.as_path() == artifact)
        .map(|(path, key)| (path.clone(), *key))
        .ok_or_else(|| DriverError::Io("a reusable unit lost its output".to_owned()))?;
    let metadata = record
        .outputs
        .iter()
        .find(|(path, _)| path.as_path() == rmeta)
        .map(|(path, key)| (path.clone(), *key));
    Ok((
        UnitOutcome {
            package: unit.package.clone(),
            name: unit.name.clone(),
            profile: unit.profile,
            kind: unit.kind,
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
pub(crate) fn rmeta_of(rlib: &Path) -> PathBuf {
    rlib.with_extension("rmeta")
}

/// Commit the new generation (§1.4 build step 6): the record, then the
/// certificate that points at it, in one store commit.
fn commit_generation(
    records: &mut FileStore,
    cert_key: &Key,
    certificate: Option<Certificate>,
    unit_records: &[UnitRecord],
) -> Result<(u64, Key), DriverError> {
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
    Ok((records.commit()?, record_key))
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

/// The workspace a build ingests: the content-parsed unit graph plus the
/// lock and member manifests the source resolution reads (§1.4 step 2).
/// The graph is the scheduling truth; the lock's registry rows and the
/// manifests' lib declarations are the W35/W36 source-resolution facts.
pub(crate) struct Fixture {
    pub graph: Graph,
    pub lock: Lockfile,
    pub manifest_of: BTreeMap<String, Manifest>,
    /// W41: the checkout directory each (package, version) resolves to
    /// through a member's declared `path` — a closure carrying two versions
    /// of one package resolves each unit's tree through the declaring
    /// member's path, never a guessed `root/<name>`.
    pub path_of: BTreeMap<(String, String), PathBuf>,
    /// W49: the ROOT PACKAGE the root manifest carries beside its
    /// `[workspace]` table, when one exists — the real-workspace shape
    /// (`ripgrep`'s root manifest declares the `rg` bin package beside the
    /// members). The slice roots on this package's units: cargo's own
    /// build edge builds the root package's closure, never a member
    /// nothing depends on (the launch corpus's feature-gated `pcre2` arm).
    /// `None` keeps the every-member slice (the generated corpora, every
    /// earlier fixture).
    pub root_package: Option<String>,
}

/// The W40 best-effort registry-manifest join, factored out of
/// [`ingest_fixture`] (W49): every lock row the checkout's manifest set
/// does not already carry, whose pinned tree the local cache extracts,
/// joins the ingest with its implicit lib synced against the tree (W49's
/// autolib fact — log 0.4.22's `[[test]]`-only manifest owns the lib the
/// lock row's unit needs).
fn join_registry_manifests(
    lock: &Lockfile,
    manifest_of: &mut BTreeMap<String, Manifest>,
    manifests: &mut Vec<Manifest>,
) {
    for package in &lock.packages {
        if manifest_of.contains_key(&package.name) {
            continue;
        }
        if !package
            .source
            .as_deref()
            .is_some_and(|source| source.starts_with("registry"))
        {
            continue;
        }
        let Ok(cache) = build_script::registry_cache_sources(&package.name) else {
            continue;
        };
        let Some(tree) = cache.iter().find(|tree| tree.version == package.version) else {
            continue;
        };
        let Ok(bytes) = fs::read(tree.dir.join("Cargo.toml")) else {
            continue;
        };
        let Ok(mut manifest) = Manifest::parse(&bytes) else {
            continue;
        };
        if manifest.package == package.name && manifest.version == package.version {
            sync_implicit_lib(&mut manifest, &tree.dir);
            manifests.push(manifest);
        }
    }
}

/// Read the fixture's lockfile and member manifests, ingest the unit graph
/// by content — never running cargo (§2.1). W37: cargo's implicit bin
/// discovery (`autobins`) joins the member manifests before the graph
/// ingests, so a `src/main.rs` autobin and `src/bin/*` files become bin
/// units without a manifest byte naming them — the same targets cargo
/// would build, resolved from the checkout's own files.
pub(crate) fn ingest_fixture(root: &Path) -> Result<Fixture, DriverError> {
    let lock_bytes = fs::read(root.join("Cargo.lock"))
        .map_err(|error| io_error("Cargo.lock is missing", &error))?;
    let lock =
        Lockfile::parse(&lock_bytes).map_err(|error| DriverError::Ingest(error.to_string()))?;
    let members = workspace_members(root)?;
    let mut manifests = Vec::new();
    let mut manifest_of = BTreeMap::new();
    let mut member_dir_of = BTreeMap::new();
    for member in &members {
        let bytes = fs::read(root.join(member).join("Cargo.toml"))
            .map_err(|error| io_error(&format!("{member}/Cargo.toml is missing"), &error))?;
        let manifest =
            Manifest::parse(&bytes).map_err(|error| DriverError::Ingest(error.to_string()))?;
        let manifest = with_discovered_bins(root, member, manifest);
        manifest_of.insert(manifest.package.clone(), manifest.clone());
        member_dir_of.insert(manifest.package.clone(), member.clone());
        manifests.push(manifest);
    }
    // W49: the root package. A real workspace's root manifest carries the
    // root package beside the `[workspace]` table (ripgrep's `ripgrep`
    // bin); its manifest joins the ingest so its bin unit exists, its
    // declared path deps resolve through the root, and the slice roots on
    // its units — cargo's own build edge. A workspace-only root manifest
    // (the generated corpora, every fixture) carries no package and keeps
    // the every-member slice.
    let root_manifest = root_package_manifest(root)?;
    let root_package = root_manifest
        .as_ref()
        .map(|manifest| manifest.package.clone());
    if let Some(manifest) = &root_manifest
        && !manifest_of.contains_key(&manifest.package)
    {
        let manifest = with_discovered_bins(root, ".", manifest.clone());
        manifest_of.insert(manifest.package.clone(), manifest.clone());
        member_dir_of.insert(manifest.package.clone(), ".".to_owned());
        manifests.push(manifest);
    }
    // W40: the closure's registry manifests join the ingest when the local
    // cargo registry cache carries them — their `[features]` sections and
    // dependency declarations are the facts the closure-wide feature
    // unification must see (a registry package's requests toward its own
    // deps are invisible to the workspace bytes alone). Best-effort: a
    // cache cargo never warmed skips silently, and the resolution rides
    // requests-plus-defaults for those packages — the compile-time
    // resolution still refuses a missing pinned tree honestly (W36's
    // machinery); this pass never guesses a neighbor version.
    join_registry_manifests(&lock, &mut manifest_of, &mut manifests);
    // W41: the declared-path map. Every member's dependency declaration
    // that spells a `path` resolves to its exact lock row (the version
    // requirement pins when the closure carries two versions of the name);
    // two members naming one (package, version) with different directories
    // refuse — the tree would be ambiguous. A declaration the lock does not
    // resolve (an optional dep the closure never enabled) contributes
    // nothing.
    let mut path_of: BTreeMap<(String, String), PathBuf> = BTreeMap::new();
    for manifest in &manifests {
        for dep in &manifest.dependencies {
            // W49: a target-gated path declaration the host triple does not
            // match resolves no tree (cargo never enabled it for this
            // target).
            if let Some(predicate) = &dep.cfg
                && !smelt_cas::cfg_matches(predicate)
            {
                continue;
            }
            let Some(path) = &dep.path else {
                continue;
            };
            let rows: Vec<&LockPackage> = lock
                .packages
                .iter()
                .filter(|row| row.name == dep.name)
                .collect();
            let row = match rows.as_slice() {
                [only] => Some(*only),
                many => many.iter().copied().find(|row| {
                    dep.version_request
                        .as_deref()
                        .is_some_and(|request| row.version == request)
                }),
            };
            let Some(row) = row else {
                continue;
            };
            // The declared `path` is relative to the DECLARING member's
            // directory (cargo's rule), not the workspace root. The tree
            // canonicalizes so the source walk sees a real directory even
            // through `..` spellings.
            let member_dir = member_dir_of
                .get(&manifest.package)
                .map_or_else(|| root.to_path_buf(), |member| root.join(member));
            let dir = member_dir.join(path);
            let dir = fs::canonicalize(&dir).unwrap_or(dir);
            match path_of.entry((dep.name.clone(), row.version.clone())) {
                std::collections::btree_map::Entry::Occupied(occupied) => {
                    if occupied.get() != &dir {
                        return Err(DriverError::Ingest(format!(
                            "the members declare {} {} at two paths ({} and {}) — the                              resolved tree would be ambiguous",
                            dep.name,
                            row.version,
                            occupied.get().display(),
                            dir.display()
                        )));
                    }
                }
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    vacant.insert(dir);
                }
            }
        }
    }
    // W49: the root package's own (package, version) resolves through the
    // root — nobody declares it a dependency, so the W41 loop above never
    // names it, and the source resolution would fall through to a
    // `root/<name>` directory that does not exist.
    if let Some(manifest) = &root_manifest {
        path_of.insert(
            (manifest.package.clone(), manifest.version.clone()),
            root.to_path_buf(),
        );
    }
    let graph =
        Graph::ingest(&lock, &manifests).map_err(|error| DriverError::Ingest(error.to_string()))?;
    Ok(Fixture {
        graph,
        lock,
        manifest_of,
        path_of,
        root_package,
    })
}

/// Sync a manifest's implicit lib target against the package's own tree
/// (cargo's autolib is a FILE fact the content-only parser cannot see):
/// `src/lib.rs` present and no `[lib]` declared ⇒ the implicit lib the
/// parser omits when other target sections exist (`[[test]]`-only
/// manifests); the file absent and the parser's implicit default lib the
/// only target ⇒ the phantom stands for a file that does not exist —
/// cleared (W49's bin-only root-package shape).
fn sync_implicit_lib(manifest: &mut Manifest, package_dir: &Path) {
    let has_lib = manifest
        .targets
        .iter()
        .any(|spec| spec.kind == TargetKind::Lib);
    if package_dir.join("src/lib.rs").is_file() {
        if !has_lib {
            manifest.targets.push(smelt_cas::TargetSpec {
                kind: TargetKind::Lib,
                name: manifest.package.clone(),
                path: None,
                proc_macro: false,
                required_features: BTreeSet::new(),
            });
        }
        return;
    }
    remove_phantom_lib(manifest);
}

/// W50 (the CORPUS-RG probe's ingest refusal): the parser's phantom
/// implicit lib must not survive a manifest that DECLARES other targets —
/// ripgrep's root manifest declares `[[bin]] rg` + `[[test]] integration`
/// beside the implicit default, so the `len() == 1` guard the W49 shape
/// wrote never fired and the slice scheduled a lib compile of a
/// `src/lib.rs` the package does not own ("manifest ripgrep declares no
/// lib target"). The phantom is the parser's own implicit shape
/// (`name == package`, `path == None`); it is removed whenever the file
/// is absent, and a manifest left with no lib target at all is bin-only.
/// An explicit `[lib]` (a declared path, or a name the package does not
/// own) never matches the phantom shape and is cargo's own error.
fn remove_phantom_lib(manifest: &mut Manifest) {
    let phantom = |spec: &smelt_cas::TargetSpec| {
        spec.kind == TargetKind::Lib && spec.name == manifest.package && spec.path.is_none()
    };
    manifest.targets.retain(|spec| !phantom(spec));
    if !manifest
        .targets
        .iter()
        .any(|spec| spec.kind == TargetKind::Lib)
    {
        // No lib target remains: the lock row's default lib unit must skip
        // this package (the bins ride discovery, which runs after this
        // rewrite — bin_only gates the default row, not the targets).
        manifest.bin_only = true;
    }
}

/// Append the member's implicit targets (cargo's `autolib`/`autobins`)
/// defaults): the `src/lib.rs` implicit lib when the manifest declares no
/// `[lib]` but the file exists, the `src/main.rs` autobin — named after
/// the package, its root spelled `src/main.rs` — and every
/// `src/bin/<stem>.rs` file and `src/bin/<dir>/main.rs` root, named after
/// the stem. A target the manifest already declares (or one whose resolved
/// root would collide with a declared bin's) is never appended twice. The
/// manifest parser stays content-only: existence is a filesystem fact, and
/// this is the only place the ingest reads the checkout's tree.
fn with_discovered_bins(root: &Path, member: &str, mut manifest: Manifest) -> Manifest {
    let package_dir = root.join(member);
    // W49: the parser's implicit default lib stands for cargo's autolib —
    // and cargo's autolib is a FILE fact (`src/lib.rs` exists), which the
    // content-only parser cannot see. A manifest that declared no target
    // section at all carries the implicit shape (one Lib spec, the package
    // name, no path); when the file is absent the package owns no lib —
    // its `src/main.rs` autobin (discovered below) is the only target —
    // and the phantom must not schedule a lib compile of a file that does
    // not exist. The explicit-`[lib]`-without-file shape is cargo's own
    // error; this rewrite never touches a manifest that declared a lib.
    if !package_dir.join("src/lib.rs").is_file() {
        remove_phantom_lib(&mut manifest);
    }
    // The implicit lib (cargo's autolib): `src/lib.rs` is a lib target even
    // when the manifest only declares bins. The spec carries no path — the
    // resolution default (`src/lib.rs`) spells it.
    if package_dir.join("src/lib.rs").is_file()
        && !manifest
            .targets
            .iter()
            .any(|spec| spec.kind == TargetKind::Lib)
    {
        manifest.targets.push(smelt_cas::TargetSpec {
            kind: TargetKind::Lib,
            name: manifest.package.clone(),
            path: None,
            proc_macro: false,
            required_features: BTreeSet::new(),
        });
    }
    let bin_specs = |path: &str, name: &str| smelt_cas::TargetSpec {
        kind: TargetKind::Bin,
        name: name.to_owned(),
        path: Some(path.to_owned()),
        proc_macro: false,
        required_features: BTreeSet::new(),
    };
    // The declared bins' resolved roots (a path-less [[bin]] defaults to
    // `src/bin/<name>.rs`) and names — the dedup sets.
    let declared: Vec<(String, String)> = manifest
        .targets
        .iter()
        .filter(|spec| spec.kind == TargetKind::Bin)
        .map(|spec| {
            let root = spec
                .path
                .clone()
                .unwrap_or_else(|| format!("src/bin/{}.rs", spec.name));
            (root, spec.name.clone())
        })
        .collect();
    let mut discovered = Vec::new();
    // The src/main.rs autobin: cargo names it after the package, and an
    // explicit [[bin]] carrying the package's name IS that target.
    let autobin_path = "src/main.rs";
    if package_dir.join(autobin_path).is_file()
        && !declared.iter().any(|(root, _)| root == autobin_path)
        && !manifest
            .targets
            .iter()
            .any(|spec| spec.kind == TargetKind::Bin && spec.name == manifest.package)
    {
        discovered.push((autobin_path.to_owned(), manifest.package.clone()));
    }
    // The src/bin/* discovery: each .rs file and each directory's main.rs,
    // named after the stem.
    let bin_dir = package_dir.join("src/bin");
    if let Ok(entries) = fs::read_dir(&bin_dir) {
        let mut roots: Vec<(String, String)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                roots.push((format!("src/bin/{stem}.rs"), stem.to_owned()));
            } else if path.is_dir() {
                let main = path.join("main.rs");
                if main.is_file()
                    && let Some(stem) = path.file_name().and_then(|name| name.to_str())
                {
                    roots.push((format!("src/bin/{stem}/main.rs"), stem.to_owned()));
                }
            }
        }
        roots.sort();
        roots.dedup();
        discovered.extend(roots);
    }
    for (root, name) in discovered {
        if !declared
            .iter()
            .any(|(declared_root, _)| *declared_root == root)
            && !declared
                .iter()
                .any(|(_, declared_name)| *declared_name == name)
        {
            manifest.targets.push(bin_specs(&root, &name));
        }
    }
    manifest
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

/// The root manifest's own `[package]`, when it carries one — the
/// real-workspace shape (`ripgrep`'s root manifest declares the root
/// package beside the `[workspace]` table). A workspace-only root
/// manifest (the generated corpora, every fixture) answers `None`.
fn root_package_manifest(root: &Path) -> Result<Option<Manifest>, DriverError> {
    let bytes = fs::read(root.join("Cargo.toml"))
        .map_err(|error| io_error("the workspace manifest is missing", &error))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| DriverError::Ingest("the workspace manifest is not UTF-8".to_owned()))?;
    let parsed: toml::Table = toml::from_str(&text).map_err(|error| {
        DriverError::Ingest(format!("the workspace manifest failed to parse: {error}"))
    })?;
    if parsed
        .get("package")
        .and_then(toml::Value::as_table)
        .is_none()
    {
        return Ok(None);
    }
    Manifest::parse(&text.into_bytes())
        .map(Some)
        .map_err(|error| DriverError::Ingest(format!("the root manifest: {error}")))
}

/// The build slice of `profile` in dependency order (a DFS post-order over
/// the unit graph's edges; §1.4: the unit DAG is `package × profile ×
/// target`, and the ingest produces a lib unit per profile — the request's
/// profile picks the slice). W36: the DFS reaches through the lock's edges,
/// so the closure's external lib units — the registry-resolved crates — are
/// admitted alongside the workspace members; their source resolution is
/// [`ingest_sources`]'s registry half. W37: the bin units join the slice —
/// a bin sits after its own package's lib (the ingest's automatic edge) and
/// after every declared dependency's lib, and compiles through the same
/// stock path. W49: the DFS roots on the root package's units when the
/// root manifest carries one (`root_package`) — cargo's own build edge
/// builds the root package's closure, never a member nothing depends on
/// (the launch corpus's feature-gated `pcre2` arm); a workspace-only root
/// keeps the every-member slice the generated corpora stand on.
pub(crate) fn schedule(graph: &Graph, profile: Profile, root_package: Option<&str>) -> Vec<usize> {
    let units = graph.units();
    let roots: Vec<usize> = match root_package {
        Some(package) => graph
            .workspace_units()
            .iter()
            .copied()
            .filter(|&index| units[index].package == package)
            .collect(),
        None => graph.workspace_units().to_vec(),
    };
    let mut order = Vec::new();
    let mut done = vec![false; units.len()];
    for &index in &roots {
        visit(units, index, &mut done, &mut order);
    }
    order.retain(|index| {
        matches!(units[*index].kind, TargetKind::Lib | TargetKind::Bin)
            && units[*index].profile == profile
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

/// The rustc argv one unit compiles with (without `argv[0]`): the stock
/// LLVM fallback path, one rlib and one standalone `.rmeta` per lib unit
/// (§2.4.5; the W08 metadata ingest reads the second output into the
/// arena), and one extension-free executable per bin unit (W37 — the
/// crate type is the unit's own target kind, and rustc names the
/// executable after the crate name). The edition is the unit's own (W35:
/// the manifest's declaration, cargo's 2015 default folded into the unit
/// key; a registry-resolved unit carries the edition its cache-tree
/// manifest declares). W40: the resolved feature set rides the argv too —
/// `--cfg feature="…"` per enabled feature, sorted (the unit's set is a
/// `BTreeSet`), so the compile sees the cfgs cargo would pass and the unit
/// key's feature fold matches the compile it names. The source rides under
/// its canonical name — the compile's inputs are the arena's records,
/// never the checkout's disk paths.
/// The path-remap flag every unit compile carries (W102): rustc embeds the
/// absolute source paths of the crate in the metadata's source-file table,
/// so the same tree compiled from two checkouts would hash differently
/// (the W87 probe's \`deps\` finding). Remapping the checkout root to one
/// stable token makes the emitted bytes — and therefore the \`deps\` read
/// key — independent of where the tree sits.
pub(crate) fn remap_prefix_arg(root: &Path) -> String {
    format!("--remap-path-prefix={}=/smelt", root.display())
}

pub(crate) fn rustc_args(
    unit: &Unit,
    source: &Path,
    deps: &[(String, PathBuf)],
    out_dir: &Path,
    emit: &str,
) -> Vec<String> {
    let crate_type = match unit.kind {
        TargetKind::Bin => "bin",
        _ => "lib",
    };
    let mut args = vec![
        format!("--edition={}", unit.edition.label()),
        "--crate-name".to_owned(),
        unit.name.clone(),
        "--crate-type".to_owned(),
        crate_type.to_owned(),
        format!("--emit={emit}"),
        "--out-dir".to_owned(),
        out_dir.display().to_string(),
        // Transitive dependencies: `--extern` binds the direct edges only,
        // and rustc resolves a dependency's own dependencies through the
        // `-L` search path. CORPUS-50's layered DAG (the W14 acceptance
        // corpus) is the first workspace whose depth reaches 2, so the
        // slice's argv grows the flag here.
        "-L".to_owned(),
        format!("dependency={}", out_dir.display()),
        "-Cdebuginfo=0".to_owned(),
        "-Copt-level=0".to_owned(),
    ];
    // W40: the resolved feature set rides the argv — `--cfg feature="…"`
    // per enabled feature, sorted (the unit's set is a `BTreeSet`) — so
    // the compile sees the cfgs cargo would pass and the unit key's
    // feature fold matches the compile it names.
    for feature in &unit.features {
        // Separate argv entries, exactly as cargo spawns them — the worker
        // drives rustc's own getopts, which reads the flag and its value
        // as two tokens.
        args.push("--cfg".to_owned());
        args.push(format!("feature=\"{feature}\""));
    }
    args.push(source.display().to_string());
    for (name, rlib) in deps {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", rlib.display()));
    }
    args
}

/// Open the mapped arena, recreating it when a previous session left it
/// torn (§3.6 invariant 5: recovery returns committed values or absence).
pub(crate) fn open_arena(path: &Path) -> Result<MappedStore, DriverError> {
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
pub(crate) fn plugin_beside(driver: &Path) -> Option<PathBuf> {
    let beside = driver.parent().unwrap_or(Path::new(".")).join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    beside.is_file().then_some(beside)
}

/// Locate the `smelt-driver` binary: walking up from this process (a demo
/// lives in `target/debug/examples`, an integration test under
/// `target/debug/deps`, and this workspace's cargo lays tests out under
/// `target/<profile>/build/<pkg>/<hash>/out`), then on `PATH`.
pub(crate) fn driver_binary() -> PathBuf {
    if let Some(driver) = std::env::var_os("SMELT_DRIVER_BINARY") {
        return PathBuf::from(driver);
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(8) {
            let candidate = dir.join("smelt-driver");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("smelt-driver")
}

/// The pinned toolchain's libdir, where the rustc private dylibs live
/// (`<sysroot>/lib`), resolved once per process. The rustup toolchain
/// directory gives the same answer without a `rustc --print sysroot`
/// subprocess (W119: that query was ~45 ms of the cold worker spawn); the
/// query stays as the fallback when the layout is not rustup's.
fn sysroot_libdir(hint: &Path) -> Option<PathBuf> {
    static LIBDIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    LIBDIR
        .get_or_init(|| rustup_toolchain_libdir(hint).or_else(rustc_sysroot_libdir))
        .clone()
}

/// Resolve `<sysroot>/lib` directly from the rustup toolchain directory
/// named by `RUSTUP_TOOLCHAIN`, the checkout's `rust-toolchain.toml`, or
/// rustup's default toolchain, in that order.
fn rustup_toolchain_libdir(hint: &Path) -> Option<PathBuf> {
    let rustup_home = std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".rustup")))?;
    let channel = std::env::var("RUSTUP_TOOLCHAIN")
        .ok()
        .filter(|name| !name.is_empty())
        .or_else(|| pinned_toolchain_channel(hint))
        .or_else(|| {
            let cwd = std::env::current_dir().ok()?;
            pinned_toolchain_channel(&cwd)
        })
        .or_else(|| {
            let settings = std::fs::read_to_string(rustup_home.join("settings.toml")).ok()?;
            toml_string(&settings, "default_toolchain")
        })?;
    toolchain_libdir(&rustup_home.join("toolchains"), &channel)
}

/// One channel's libdir under the rustup toolchains directory: exact name
/// when rustup keeps it un-suffixed, otherwise the single host-suffixed
/// directory that carries `<channel>-<host>`.
fn toolchain_libdir(toolchains: &Path, channel: &str) -> Option<PathBuf> {
    let exact = toolchains.join(channel).join("lib");
    if exact.is_dir() {
        return Some(exact);
    }
    let prefix = format!("{channel}-");
    let mut matches = std::fs::read_dir(toolchains)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
                && path.join("lib").is_dir()
        });
    let found = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(found.join("lib"))
}

/// The `channel = "..."` value of the nearest ancestor's
/// `rust-toolchain.toml`, if present.
fn pinned_toolchain_channel(dir: &Path) -> Option<String> {
    dir.ancestors().find_map(|ancestor| {
        let text = std::fs::read_to_string(ancestor.join("rust-toolchain.toml")).ok()?;
        toml_string(&text, "channel")
    })
}

/// The string value of `key = "..."` in a flat TOML table.
fn toml_string(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line = line.trim();
        let value = line.strip_prefix(key)?.trim_start();
        let value = value.strip_prefix('=')?.trim();
        let value = value.strip_prefix('"')?.strip_suffix('"')?;
        Some(value.to_owned())
    })
}

/// The fallback sysroot probe: one `rustc --print sysroot` subprocess.
fn rustc_sysroot_libdir() -> Option<PathBuf> {
    let output = Command::new("rustc")
        .arg("--print")
        .arg("sysroot")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sysroot = String::from_utf8(output.stdout).ok()?;
    let libdir = PathBuf::from(sysroot.trim()).join("lib");
    libdir.is_dir().then_some(libdir)
}

/// `LD_LIBRARY_PATH` value that keeps any existing loader path in front.
fn loader_path(variable: &str, libdir: &Path) -> String {
    match std::env::var_os(variable) {
        Some(existing) => format!("{}:{}", libdir.display(), existing.to_string_lossy()),
        None => libdir.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{DriverError, Error, pinned_toolchain_channel, toolchain_libdir};
    use std::path::{Path, PathBuf};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("smelt-w119-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("a scratch directory");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn touch_dir(path: &Path) {
        std::fs::create_dir_all(path).expect("a scratch directory");
    }

    #[test]
    fn a_host_suffixed_rustup_toolchain_resolves_to_its_libdir() {
        let scratch = Scratch::new("suffixed");
        let toolchains = scratch.0.join("toolchains");
        let lib = toolchains
            .join("nightly-2026-12-06-aarch64-apple-darwin")
            .join("lib");
        touch_dir(&lib);
        assert_eq!(
            toolchain_libdir(&toolchains, "nightly-2026-12-06"),
            Some(lib)
        );
    }

    #[test]
    fn an_exact_rustup_toolchain_name_resolves_too() {
        let scratch = Scratch::new("exact");
        let toolchains = scratch.0.join("toolchains");
        let lib = toolchains.join("custom-nightly").join("lib");
        touch_dir(&lib);
        assert_eq!(toolchain_libdir(&toolchains, "custom-nightly"), Some(lib));
    }

    #[test]
    fn an_ambiguous_prefix_matrix_falls_back_to_rustc() {
        let scratch = Scratch::new("ambiguous");
        let toolchains = scratch.0.join("toolchains");
        touch_dir(&toolchains.join("nightly-2026-12-06-aarch64-apple-darwin/lib"));
        touch_dir(&toolchains.join("nightly-2026-12-06-x86_64-unknown-linux-gnu/lib"));
        assert_eq!(toolchain_libdir(&toolchains, "nightly-2026-12-06"), None);
    }

    #[test]
    fn the_pinned_channel_is_read_from_an_ancestor_checkout() {
        let scratch = Scratch::new("pinned");
        std::fs::write(
            scratch.0.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"nightly-2026-12-06\"\n",
        )
        .expect("a toolchain file");
        let nested = scratch.0.join("target/smelt");
        touch_dir(&nested);
        assert_eq!(
            pinned_toolchain_channel(&nested),
            Some("nightly-2026-12-06".to_owned())
        );
    }

    // §2.1's exit-3 class must survive the driver edge: the store error
    // keeps its typed variant on `DriverError::Store` instead of
    // flattening into an `Io` string (INV-05), so `is_corruption`
    // classifies it.
    #[test]
    fn a_typed_store_error_keeps_its_corruption_class_through_drivererror() {
        let error = DriverError::from(Error::Torn);
        assert_eq!(error, DriverError::Store(Error::Torn));
        assert!(error.is_corruption(), "a torn store is corruption");
        assert!(
            DriverError::from(Error::WrongBytes).is_corruption(),
            "served-wrong-bytes is corruption"
        );
    }

    #[test]
    fn refusals_that_served_no_corrupt_bytes_stay_out_of_the_class() {
        assert!(
            !DriverError::from(Error::NotFound).is_corruption(),
            "an absent key is staleness, not corruption"
        );
        assert!(!DriverError::Io("pipe closed".to_owned()).is_corruption());
        assert!(!DriverError::Worker("job refused".to_owned()).is_corruption());
        assert!(!DriverError::Ingest("no [package]".to_owned()).is_corruption());
    }
}
