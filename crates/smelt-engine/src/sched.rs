//! The two-phase FE/CG scheduler: the real wiring of §2.3.6.
//!
//! §2.3.6 of `docs/ARCHITECTURE.md`:
//!
//! > "Each crate = two nodes: FE (front-end→metadata) and CG
//! >  (codegen→ingots). **Edge A→B gates `B.FE` on `A.FE`, NOT `A.CG`** —
//! >  `A.CG` overlaps `B.FE`.
//! >  Chase-Lev lock-free deques, one per worker, steal from tail, no
//! >  global run-queue lock. P-cores ← FE (typeck latency-critical); E-cores
//! >  ← CG/link/IO. … Global jobserver (§2.1) caps total FE threads to
//! >  P-core count. … Page-fault storms killed: `madvise(MADV_WILLNEED)` +
//! >  `MAP_POPULATE` on CAS segments at open."
//!
//! The sans-IO contract lives in the cas core ([`smelt_cas::dag_schedule`]
//! and its planted controls); this module is the real I/O edge driving it,
//! over the §2.4.5 lifecycle the engine already runs (W14):
//!
//! * **FE(u)** is the unit's `-Zcodegen-backend` attempt (§2.4.1): the
//!   front-end runs through the plugin, and the node completes when the
//!   session's standalone `.rmeta` is committed into the shared arena
//!   under the plan's §2.3.4 address — W08's ingest edge, moved to the
//!   phase boundary the edge rule gates on. The `.rmeta` is observed
//!   mid-flight (a two-stable read: unchanged length across a poll tick,
//!   the plan's `rust` magic verified) so a dependent's FE unlocks while
//!   the attempt's tail still runs, and at the latest at the attempt's own
//!   outcome. The commit rides the cas open path the plan's pre-touch
//!   already serves (`MAP_POPULATE` + `MADV_WILLNEED`, `smelt-cas`
//!   `mapped.rs` §2.3.6).
//! * **CG(u)** is the stock re-invocation (§2.4.5): `--emit=link,metadata`
//!   (W50 — the rlib artifact of record PLUS the session's own `.rmeta`, so
//!   the out-dir pair stays internally consistent at the CG generation; the
//!   attempt's stale `.rmeta` would shadow the fresh rlib in every `-L`
//!   metadata walk — CORPUS-50's depth-2 plugin-path cold build refused
//!   there, E0460). It gates on its dependencies' CG — the stock loader
//!   reads their rlibs from disk — and re-commits the pair at the CG
//!   harvest, so the reuse vouches and the FE gates read the generation
//!   the files carry. A bin keeps `--emit=link` (its metadata emit is an
//!   empty file nothing gates on). On the covered path (§5 W46: the
//!   attempt's whole emit covered, the linked ingots the artifact of
//!   record) the unit runs no stock re-invocation: its CG node is the
//!   wave-end covered close, the coordinator's own ingot link, recorded in
//!   the trace as a non-dispatched CG run ([`harvest_covered_unit`]) — the
//!   lifecycle's CG half exists in the trace whatever path settled it.
//! * **`QoS` (§2.3.6).** Slots split P/E: FE dispatches only onto P-class
//!   slots; CG prefers E-class slots, whose worker processes lower their
//!   own priority (`nice` + `SCHED_BATCH` on Linux,
//!   `pthread_set_qos_class_self_np` on macOS — announced by
//!   `SMELT_DRIVER_QOS`). An idle slot first pops its own deque, then
//!   steals from another slot's tail.
//! * **Chase-Lev deques (D-10).** Every slot owns a
//!   `crossbeam_deque::Worker`/`Stealer` pair; there is no global
//!   run-queue lock — the structure test in `tests/m2_sched_real.rs` pins
//!   it against this source.
//! * **Jobserver (§2.1).** The coordinator holds a [`Jobserver`] grant for
//!   every FE window (dispatch → metadata commit), so concurrent FE work
//!   never exceeds the core budget; the trace is the oracle's evidence.
//!
//! One worker process runs one compile at a time (§2.3.1), so a node's
//! window is what the coordinator observes of that process: FE = dispatch
//! → committed metadata, CG = dispatch → harvested rlib. The two answers a
//! unit can resolve without a worker carry non-dispatched rows in the same
//! vocabulary: a reuse resolution stamps zero-length FE and CG rows
//! ([`resolve_reuse`]), and a covered close stamps the CG row carrying the
//! link's real span ([`harvest_covered_unit`]). With the plugin absent
//! (`plugin = None`, no dylib beside the driver) a unit's FE and CG
//! collapse into one stock session — the trace marks those CG runs
//! `joint`, and the FE gate also waits for dependencies' CG, because a
//! stock session reads dep rlibs from disk.
//!
//! The trace ([`SchedTrace`]) records every run's window and class; its
//! [`SchedTrace::audit`] re-checks the plan's edges against the observed
//! reality — FE after its dependencies' metadata, CG after its own FE, FE
//! on P, FE tokens under the cap — and reports every `A.CG ∥ B.FE`
//! overlap it finds, over dispatched stock re-invocations and covered
//! closes alike. `BuildReport` carries it, so `tests/m2_sched_real.rs`
//! pins the W14 acceptance: on CORPUS-50, `A.CG` overlaps `B.FE`.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crossbeam_deque::Steal;
use smelt_cas::{
    Class, FileStore, Grant, Group, Image, Jobserver, Key, MappedStore, MixedEmitRecord, Phase,
    Profile, ReadList, SpeculationRecord, Store, Tag, TargetKind, covered_emit_key,
    crate_identity_key, crate_ingot_index_key, explain, metadata_key, metadata_serve_key,
    mixed_emit_key, speculation_head_decode, speculation_head_key,
};

use crate::pool::{
    BuildAnswer, BuildPass, DriverError, HarvestedUnit, Pool, UnitOutcome, UnitRecord, io_error,
    reused_outcome, rmeta_of, rustc_args,
};
use crate::proto::{Job, Outcome, Report};

/// The magic every standalone `.rmeta` opens with; a mid-flight read
/// without it is a torn write, never committed (§3.6 invariant 5).
const RMETA_MAGIC: [u8; 4] = *b"rust";

/// The mid-flight poll cadence: one tick of outcome wait between two
/// stability probes of an in-flight FE's `.rmeta` length.
const POLL_TICK: Duration = Duration::from_millis(2);

/// How many worker processes may attempt one node before the build fails
/// (§2.3.2: a crashed node re-runs on another worker; the third failure is
/// a compile failure, not a crash to retry forever).
const NODE_ATTEMPTS: u8 = 3;

/// One observed run of a scheduler node (§2.3.6's FE/CG split) in wall
/// time. A reuse-resolved node (`dispatched == false`) occupies no worker:
/// its window is the decision instant, and its evidence is the prior
/// generation's verified outputs.
#[derive(Clone, Debug)]
pub struct SchedRun {
    /// The unit's position in the scheduled slice (0-based over the lib
    /// units the build schedules).
    pub unit: usize,
    /// The unit's graph index (the position's entry in
    /// `BuildReport.units`).
    pub graph_index: usize,
    /// The unit's package name.
    pub package: String,
    /// The unit's lib target name.
    pub name: String,
    /// Which half of the crate this run drove.
    pub phase: Phase,
    /// The core class of the slot the run executed on.
    pub class: Class,
    /// Microseconds from the build's start to the node's dispatch (or
    /// decision, for a reuse-resolved node).
    pub start_us: u64,
    /// Microseconds to the node's commit: metadata into the arena for FE,
    /// the harvested rlib for CG.
    pub commit_us: u64,
    /// Whether a worker process ran the node (`false` = reuse-resolved,
    /// warm-served from a speculation record, or the covered close — the
    /// wave-end resolution's settle the coordinator runs itself).
    pub dispatched: bool,
    /// Whether FE and CG shared one worker session (the no-plugin mode, or
    /// a future Forge that compiles the whole unit in its attempt).
    pub joint: bool,
    /// Whether the FE answered from a watch session's speculation record
    /// (§1.4 2c, W30's warm hand-off): the reuse gate vouched the record's
    /// evidence against the build's current inputs and adopted the
    /// speculated `.rmeta` instead of dispatching a worker.
    pub speculated: bool,
    /// The node's own session wall (the dedicated measurement row, the
    /// flake-retirement's split): the `compiler_entrypoint` call the
    /// worker reported for THIS node's session — `None` when no worker
    /// session ran (reuse-resolved, warm-served) or the outcome carried
    /// no report. The window `start_us..commit_us` stays the
    /// coordinator's honest wall, but it structurally carries the pool
    /// pickup, the pipe round-trip, and a design-legal fallback respawn's
    /// spawn+remap (§2.3.2) — terms that ride no session's work and sit
    /// in the host's ±15-20 ms noise band. The row isolates the signal a
    /// warm-path detector reads: the session itself, respawn cost split
    /// out of it.
    pub session_wall_us: Option<u64>,
}

impl SchedRun {
    /// The node answered from the prior generation: no worker ran and no
    /// speculation record served it — the reuse decision's resolution.
    #[must_use]
    pub fn reused(&self) -> bool {
        !self.dispatched && !self.speculated
    }
}

/// The scheduler's observed run of the build: every node's window, the
/// jobserver budget the FE holds were capped at, and the edge sets the
/// audit re-checks. `BuildReport` carries it; [`SchedTrace::audit`] is the
/// W14 acceptance's oracle over reality.
#[derive(Clone, Debug, Default)]
pub struct SchedTrace {
    /// Every run, in commit order.
    pub runs: Vec<SchedRun>,
    /// The FE-token budget (the jobserver's cap, §2.1).
    pub fe_cap: u32,
    /// Each unit's FE gates: the slice positions whose metadata must
    /// commit first (§2.3.6's edge rule), indexed like [`SchedRun::unit`].
    pub fe_deps: Vec<Vec<usize>>,
    /// The FE-boundary metadata commits' observed latencies (W39's S3
    /// instrumentation): the `.rmeta`'s last write → the coordinator's
    /// commit, with the boundary that closed it. Empty on traces that
    /// never built (the fixtures).
    pub poll_commits: Vec<PollCommit>,
}

/// Which boundary committed a front-end's metadata (§2.3.6): the
/// mid-flight stability probe's poll, or the outcome harvest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollBoundary {
    /// The mid-flight stability probe committed it — the poll cadence's
    /// path: the `POLL_TICK` cadence gates when the dependent's gate
    /// opens.
    Poll,
    /// The outcome harvest committed it — the worker's own tail end
    /// delivered the attempt before the probe saw the bytes stable twice.
    Harvest,
}

/// One front-end metadata commit's observed latency (W39's S3
/// instrumentation): the microseconds between the `.rmeta` file's last
/// write (the FE session's final metadata bytes landing on disk) and the
/// coordinator's commit — the moment a dependent's gate may open
/// (§2.3.6). The poll-boundary commits are the ones the `POLL_TICK`
/// cadence gates: their latency is the cadence's cost, measured BEFORE
/// the cadence changes (§5 W39: "measure `POLL_TICK` (sched.rs:88, 2 ms)
/// against the FE-boundary commit latency before changing it").
#[derive(Clone, Debug)]
pub struct PollCommit {
    /// The unit's position in the scheduled slice.
    pub unit: usize,
    /// The unit's package name.
    pub package: String,
    /// The unit's lib target name.
    pub name: String,
    /// Microseconds from the `.rmeta`'s last write to the commit.
    pub latency_us: u64,
    /// Which boundary committed the metadata.
    pub boundary: PollBoundary,
}

/// The §4.3-style summary over the poll-boundary commits: the p50/p99 of
/// the poll-induced FE-boundary latency, the sample count, and the
/// commits the outcome harvest closed instead — a different mechanism,
/// counted but never mixed into the cadence's percentiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollLatencyRow {
    /// The p50 poll-induced commit latency, in microseconds.
    pub p50_us: u64,
    /// The p99 poll-induced commit latency, in microseconds.
    pub p99_us: u64,
    /// The mid-flight (poll-boundary) commits summarized.
    pub samples: usize,
    /// The commits the outcome harvest closed instead.
    pub harvest_commits: usize,
}

/// The poll row over a trace's FE-boundary commits: the nearest-rank
/// p50/p99 across the poll-boundary commits, the sample count, and the
/// harvest-boundary count. `None` when no metadata commit was observed at
/// all; a row with zero samples is the honest harvest-only answer (every
/// front-end resolved at its outcome harvest, so the cadence never gated a
/// dependent) and still carries the harvest count.
#[must_use]
pub fn poll_latency_row(trace: &SchedTrace) -> Option<PollLatencyRow> {
    if trace.poll_commits.is_empty() {
        return None;
    }
    let mut poll_us: Vec<u64> = trace
        .poll_commits
        .iter()
        .filter(|commit| commit.boundary == PollBoundary::Poll)
        .map(|commit| commit.latency_us)
        .collect();
    let harvest_commits = trace
        .poll_commits
        .iter()
        .filter(|commit| commit.boundary == PollBoundary::Harvest)
        .count();
    poll_us.sort_unstable();
    // Zero samples (a harvest-only trace) reports zero percentiles: there
    // is no poll-induced latency to summarize.
    let p50 = poll_us.get(poll_us.len() / 2).copied().unwrap_or(0);
    let p99 = poll_us.last().copied().unwrap_or(p50);
    Some(PollLatencyRow {
        p50_us: p50,
        p99_us: p99,
        samples: poll_us.len(),
        harvest_commits,
    })
}

/// The mid-flight poll cadence, in whole milliseconds, as the INV-12
/// rows record it (`POLL_TICK`, sched.rs:88 — the plan names the 2 ms
/// default).
#[must_use]
pub fn poll_tick_ms() -> u64 {
    u64::try_from(POLL_TICK.as_millis()).unwrap_or(u64::MAX)
}

/// Record one FE-boundary commit's latency (W39's S3): the age of the
/// `.rmeta` file's final bytes at the commit instant — how long the
/// metadata sat on disk before the coordinator observed it stable twice
/// and opened the dependents' gates. A clock skew that puts the write
/// "in the future" saturates at 1 µs; a file that cannot be stat'd
/// records nothing (the commit's evidence is the arena's record, not
/// this row).
fn record_poll_commit(
    trace: &mut SchedTrace,
    slice: &[SliceUnit],
    position: usize,
    rmeta: &Path,
    boundary: PollBoundary,
) {
    let Ok(meta) = fs::metadata(rmeta) else {
        return;
    };
    let Ok(written) = meta.modified() else {
        return;
    };
    let latency = SystemTime::now()
        .duration_since(written)
        .unwrap_or(Duration::from_micros(1));
    let unit = &slice[position];
    trace.poll_commits.push(PollCommit {
        unit: position,
        package: unit.package.clone(),
        name: unit.name.clone(),
        latency_us: u64::try_from(latency.as_micros())
            .unwrap_or(u64::MAX)
            .max(1),
        boundary,
    });
}

/// One edge the audit found broken against the observed trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedViolation {
    /// A dispatched FE started before a dependency's metadata committed
    /// (§2.3.6's edge rule).
    Race {
        /// The dependent that started early.
        unit: usize,
        /// The dependency whose metadata was not yet committed.
        dep: usize,
    },
    /// A dispatched CG started before its own FE committed (§2.3.6: FE
    /// then CG; joint sessions are exempt — one process drives both
    /// halves).
    CgBeforeFe {
        /// The unit whose CG overtook its FE.
        unit: usize,
    },
    /// A dispatched FE ran on an E-class slot (§2.3.6: P-cores ← FE).
    FeOnE {
        /// The unit whose FE lost its P-class pin.
        unit: usize,
    },
    /// Concurrent FE token holds exceeded the jobserver's cap (§2.1).
    FeOverCap {
        /// The worst observed concurrency.
        held: u32,
        /// The budget it had to fit.
        cap: u32,
    },
}

/// The audit's findings for one trace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SchedAudit {
    /// Every violation, in detection order.
    pub violations: Vec<SchedViolation>,
    /// The `A.CG ∥ B.FE` overlaps the edge rule created: `(dependency,
    /// dependent)` slice positions where the dependent's FE started before
    /// the dependency's CG committed — over dispatched stock re-invocations
    /// and covered closes alike (the covered close's CG row carries the
    /// wave-end settle a dispatched dependent's FE started before). The W14
    /// acceptance asserts this is non-empty on CORPUS-50.
    pub overlaps: Vec<(usize, usize)>,
}

impl SchedTrace {
    /// Re-check the plan's edges against the observed runs (§2.3.6, §2.1):
    /// FE after dependencies' metadata, CG after its own FE, FE on P, FE
    /// tokens under the cap, and every `A.CG ∥ B.FE` overlap.
    #[must_use]
    pub fn audit(&self) -> SchedAudit {
        let mut audit = SchedAudit::default();
        let commit_of = |phase: Phase, unit: usize| -> Option<u64> {
            self.runs
                .iter()
                .find(|run| run.phase == phase && run.unit == unit)
                .map(|run| run.commit_us)
        };
        for run in &self.runs {
            if run.phase == Phase::Fe && run.dispatched {
                for &dep in &self.fe_deps[run.unit] {
                    if let Some(dep_commit) = commit_of(Phase::Fe, dep)
                        && run.start_us < dep_commit
                    {
                        audit.violations.push(SchedViolation::Race {
                            unit: run.unit,
                            dep,
                        });
                    }
                }
                if run.class == Class::E {
                    audit
                        .violations
                        .push(SchedViolation::FeOnE { unit: run.unit });
                }
            }
            if run.phase == Phase::Cg
                && run.dispatched
                && !run.joint
                && let Some(fe_commit) = commit_of(Phase::Fe, run.unit)
                && run.start_us < fe_commit
            {
                audit
                    .violations
                    .push(SchedViolation::CgBeforeFe { unit: run.unit });
            }
        }
        // §2.3.6's overlap: a dependent's FE started while its dependency
        // was still in CG. Recorded for every edge that created one.
        for (unit, deps) in self.fe_deps.iter().enumerate() {
            let Some(fe_start) = self
                .runs
                .iter()
                .find(|run| run.phase == Phase::Fe && run.unit == unit && run.dispatched)
                .map(|run| run.start_us)
            else {
                continue;
            };
            for &dep in deps {
                if let Some(cg_commit) = commit_of(Phase::Cg, dep)
                    && fe_start < cg_commit
                {
                    audit.overlaps.push((dep, unit));
                }
            }
        }
        // §2.1 jobserver oracle: sweep the dispatched FE windows in time
        // order and flag any instant the concurrent holds exceeded the cap.
        let mut holds: Vec<(u64, i32)> = Vec::new();
        for run in &self.runs {
            if run.phase == Phase::Fe && run.dispatched {
                holds.push((run.start_us, 1));
                holds.push((run.commit_us, -1));
            }
        }
        holds.sort_unstable();
        let mut concurrent = 0_i32;
        let mut worst = 0_i32;
        for (_, delta) in holds {
            concurrent += delta;
            worst = worst.max(concurrent);
        }
        let cap = i32::try_from(self.fe_cap).unwrap_or(i32::MAX);
        if worst > cap {
            audit.violations.push(SchedViolation::FeOverCap {
                held: u32::try_from(worst).unwrap_or(u32::MAX),
                cap: self.fe_cap,
            });
        }
        audit
    }
}

/// Which half of a unit the node drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodePhase {
    Fe,
    Cg,
}

impl NodePhase {
    fn trace_phase(self) -> Phase {
        match self {
            Self::Fe => Phase::Fe,
            Self::Cg => Phase::Cg,
        }
    }
}

/// Work parked in a slot's deque: the node, its job, and the paths the
/// phase boundary observes. Moving it into an [`InFlight`] keeps it
/// available for the §2.3.2 requeue when a worker crashes mid-node.
struct Pending {
    position: usize,
    phase: NodePhase,
    job: Job,
    /// The `.rmeta` the FE's metadata commit reads (the CG's stock
    /// session leaves it untouched).
    rmeta: PathBuf,
    /// How many worker processes have attempted this node.
    attempts: u8,
}

impl Pending {
    fn rmeta_of_job(&self) -> &Path {
        &self.rmeta
    }
}

/// The slot-local state one dispatch occupies: the node, the jobserver
/// grant the FE window holds, and the `.rmeta` stability probe.
struct InFlight {
    pending: Pending,
    grant: Option<Grant>,
    rmeta_len: Option<u64>,
    /// The last probed `.rmeta` content key. The stability probe compares
    /// CONTENT, not just length: a metadata file rewritten in place can sit
    /// at one length across two polls while its bytes still move, and a
    /// length-stable-but-torn commit made dependents compile against
    /// different bytes of the same crate — two SVHs of one crate name in
    /// one dep graph, which rustc reports as colliding `StableCrateId`
    /// values (the no-plugin CORPUS-50 cold build surfaced it; the
    /// plugin-fallback flow's CG re-invocation masked the window).
    rmeta_key: Option<Key>,
    /// The FE node's metadata already committed mid-flight (§2.3.6: the
    /// phase boundary is the commit, not the outcome).
    fe_committed: bool,
}

/// One unit's scheduling state across the two phases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Gates not yet satisfied (or the decision still pending).
    Waiting,
    /// FE committed — the metadata is in the arena under the §2.3.4
    /// address, dependents' FE gates may open.
    FeCommitted,
    /// Both phases resolved: the unit's record is final.
    Done,
}

struct SliceUnit {
    graph_index: usize,
    package: String,
    name: String,
    /// W41: the artifact suffix for a crate-name-collided lib unit
    /// (`-<8 hex>`); empty for every unit whose name is unique in the
    /// slice — its artifacts stay unsuffixed.
    disambiguator: String,
    unit_key: Key,
    profile: Profile,
    /// The unit's target kind (W37): a lib rides the full two-phase FE/CG
    /// flow (dependents' metadata gates read its `.rmeta`); a bin is
    /// CG-only — nothing gates on a bin's metadata (rustc's `--emit=metadata`
    /// for a bin crate is an empty file, measured), so the bin goes straight
    /// to its stock link once its dependencies' rlibs land.
    kind: TargetKind,
    /// The slice positions whose FE must commit before this unit's FE.
    fe_deps: Vec<usize>,
    /// The slice positions whose CG must commit before this unit's CG.
    cg_deps: Vec<usize>,
    stage: Stage,
    /// The FE node queued for dispatch (parked in a slot deque).
    fe_queued: bool,
    /// The CG node queued for dispatch.
    cg_queued: bool,
    /// The committed metadata pair: the attempt's `.rmeta` bytes under the
    /// §2.3.4 address — what dependents' sessions are served.
    metadata: Option<(PathBuf, Key)>,
    /// The rlib's content key, fresh (CG harvest) or prior-verified
    /// (reuse); the record's `deps` group folds it. For a bin, the
    /// executable's content key.
    rlib_key: Option<Key>,
    /// The unit's final record, in schedule order.
    record: Option<UnitRecord>,
    /// The unit's report answer.
    outcome: Option<UnitOutcome>,
    /// §5 W46's coverage telemetry, resolved at the attempt's outcome:
    /// `Some(true)` when this attempt's full-coverage emit vouched (the
    /// covered-emit record names the live identity derivation and the
    /// ingot index stands), `Some(false)` when the crate refused or the
    /// telemetry is absent or stale. The covered unit's stock-CG decision
    /// resolves at the FE wave's end (`resolve_covered_pending`).
    covered: Option<bool>,
    /// Trace windows, closed at the phase boundaries.
    fe_run: Option<SchedRun>,
    cg_run: Option<SchedRun>,
}

impl SliceUnit {
    /// The covered unit's artifact of record: the linked-ingot binding
    /// table the gate exports beside where the stock rlib would have
    /// landed (§5 W46). W41's per-unit suffix rides, exactly like the
    /// rlib's.
    fn ingot_link_path(&self, out_dir: &Path) -> PathBuf {
        out_dir.join(format!("lib{}{}.ingot-link", self.name, self.disambiguator))
    }

    /// The artifact path the record keeps: the out dir's canonical name —
    /// `lib<name>.rlib` for a lib, the extension-free executable named
    /// after the crate name for a bin (rustc's `--crate-type=bin
    /// --emit=link` output). W41: a crate-name-collided lib unit's
    /// artifacts carry the per-unit suffix, so two versions of one package
    /// write distinct files.
    fn rlib_path(&self, out_dir: &Path) -> PathBuf {
        if self.kind == TargetKind::Bin {
            out_dir.join(&self.name)
        } else {
            out_dir.join(format!("lib{}{}.rlib", self.name, self.disambiguator))
        }
    }

    /// The `.rmeta` beside it: the FE's committed output.
    fn rmeta_path(&self, out_dir: &Path) -> PathBuf {
        rmeta_of(&self.rlib_path(out_dir))
    }
}

/// The scheduler's mutable run state (§2.3.6): the per-slot deques and
/// their in-flight nodes, the ready queues the gates feed, the dispatch
/// cursors, the observed trace, and the pass's clock. One owner keeps the
/// drive loop's steps short and their signatures small.
struct RunState {
    slots: Vec<Slot>,
    inflight: Vec<Option<InFlight>>,
    ready_fe: VecDeque<usize>,
    ready_cg: VecDeque<usize>,
    fe_cursor: usize,
    cg_cursor: usize,
    dispatched_any: bool,
    base: Instant,
    trace: SchedTrace,
    /// The sessions' own phase timings (§5 W45), keyed by the row's name
    /// and summed `(µs, session count)` over the build's dispatched
    /// sessions.
    worker_timings: std::collections::BTreeMap<String, (u64, u64)>,
    /// The build cycle's evidence read view (W55): the plugin's evidence
    /// store opened ONCE per cycle and re-opened only when the file grew
    /// past the held snapshot (the grown-file discipline the per-probe
    /// open applied) — the vouch, the resolution's re-links, and the
    /// harvest all read through one view, so a warm cycle's
    /// `evidence_open` opens for the dirty unit only.
    evidence: EvidenceView,
}

impl RunState {
    /// The cycle's fresh run state: the pool's slot classes, empty ready
    /// queues, the cycle clock, and the observed trace's dependency table.
    fn new(pool: &Pool, fe_cap: u32, slice: &[SliceUnit]) -> Self {
        Self {
            slots: pool
                .classes()
                .iter()
                .map(|class| Slot::new(*class))
                .collect(),
            inflight: (0..pool.slots()).map(|_| None).collect(),
            ready_fe: VecDeque::new(),
            ready_cg: VecDeque::new(),
            fe_cursor: 0,
            cg_cursor: 0,
            dispatched_any: false,
            base: Instant::now(),
            trace: SchedTrace {
                runs: Vec::new(),
                fe_cap,
                fe_deps: slice.iter().map(|unit| unit.fe_deps.clone()).collect(),
                poll_commits: Vec::new(),
            },
            worker_timings: std::collections::BTreeMap::new(),
            evidence: EvidenceView::new(),
        }
    }

    /// No node is running or queued anywhere: a state only a stuck gate
    /// can produce (§2.3.2's stall report).
    fn is_idle(&self) -> bool {
        self.inflight.iter().all(Option::is_none)
            && self.slots.iter().all(Slot::is_empty)
            && self.ready_fe.is_empty()
            && self.ready_cg.is_empty()
    }
}

/// The covered path's resident ride state (W55): the dev image the covered
/// closes link into, held ACROSS build cycles by the resident build
/// session (the W45 pool precedent — the pool rides in from the caller,
/// and now the bindings ride with it), plus the names the live image
/// already carries. A warm cycle's inherited covered units whose name is
/// in the set ride the live image: their GOT entries are already mapped
/// and published, so the resolution neither re-opens their evidence nor
/// re-links their ingots — the cycle opens/links only the dirty unit. A
/// freshly mapped image carries nothing, so mapping clears the set (the
/// set and the image always move together); a one-shot `run_build` holds
/// the default (empty) state for its one cycle and pays ONE open/link
/// pass, per-unit re-opens and inherited re-links within the cycle being
/// the floor the view kills.
#[derive(Default)]
pub(crate) struct CoveredCycle {
    /// The ride image: `None` until the first covered close maps one (the
    /// lazy map the cycle's first close owns), held across cycles.
    image: Option<Image>,
    /// The unit names whose recorded ingot set the live image carries —
    /// the ride set the wave-end resolution reads.
    linked: HashSet<String>,
}

/// The build cycle's evidence read view (W55): one [`FileStore`] snapshot
/// of the plugin's evidence store per cycle, re-opened only when the file
/// has grown past the bytes the held snapshot carries. The per-probe open
/// the W46 gate applied exists to see a concurrent writer's commit (the
/// grown-file discipline); within a cycle the only writers are the FE
/// sessions themselves, so a length check is the honest staleness test —
/// an unchanged length means the held snapshot IS the file's committed
/// tip, and the vouch, the resolution's re-links, and the dirty unit's
/// harvest share the one open. A `u64::MAX` metadata miss re-opens and
/// reports the honest failure, exactly like the per-probe open did.
struct EvidenceView {
    store: Option<FileStore>,
    opened_len: u64,
}

impl EvidenceView {
    fn new() -> Self {
        Self {
            store: None,
            opened_len: 0,
        }
    }

    /// The cycle's evidence store: held when the file's length still
    /// matches the snapshot's, re-opened (and re-accounted under
    /// `EVIDENCE_OPEN`) when a writer grew it. `None` is the failed open
    /// the caller already degrades honestly (the vouch answers false, the
    /// resolution flips to stock).
    fn get(&mut self, path: &Path) -> Option<&FileStore> {
        let length = fs::metadata(path).map_or(u64::MAX, |meta| meta.len());
        if self.store.is_none() || length != self.opened_len {
            if let Ok(store) = FileStore::open_evidence(path) {
                self.opened_len = length;
                self.store = Some(store);
            } else {
                self.store = None;
                return None;
            }
        }
        self.store.as_ref()
    }
}

/// One delivered outcome paired with its slot and the in-flight node it
/// belongs to: what [`Pool::poll`] hands the harvest step (§2.3.1).
struct Delivered {
    slot: usize,
    in_flight: InFlight,
    outcome: io::Result<Outcome>,
}

/// Drive the build pass through the two-phase FE/CG scheduler (§2.3.6):
/// FE nodes gate on dependencies' metadata, CG nodes on dependencies' CG,
/// per-slot Chase-Lev deques with tail stealing route the work, and the
/// jobserver caps the concurrent FE windows. The pass's answer comes back
/// with the observed trace for the caller's report.
///
/// # Errors
///
/// Returns [`DriverError::Worker`] when a unit fails to compile or a node
/// exhausts its crash retries, and [`DriverError::Io`] when the stores,
/// the pipes, or the scheduler's own invariants fail.
pub(crate) fn drive_two_phase(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    arena: &mut MappedStore,
    pool: &mut Pool,
    covered: &mut CoveredCycle,
) -> Result<BuildAnswer, DriverError> {
    let mut slice = build_slice(pass);
    // The worker pool rides in from the caller (§5 W45's resident warm
    // path): the resident build session creates it ONCE at session open
    // and keeps it alive across warm cycles — no per-cycle re-spawn, so a
    // warm cycle's sessions re-open the dep-graph their predecessor saved
    // (§2.3.5) in workers whose arena mapping and incremental directory
    // are already warm. The one-shot `run_build` creates the same pool at
    // session open and shuts it down after its one cycle.
    // §2.1: the FE-token budget is the machine's core count — every
    // front-end the pool starts holds one token from dispatch to metadata.
    let fe_cap = u32::try_from(
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .max(1),
    )
    .unwrap_or(u32::MAX);
    let jobserver = Jobserver::new(fe_cap);
    // §5 W55: the build cycle's shared dev image RIDES the resident build
    // session (the W45 pool precedent) — taken out of the caller's
    // [`CoveredCycle`] for this pass and returned at the end, so a warm
    // cycle's covered closes link into the image their predecessors
    // already populated and the inherited covered units ride the live
    // bindings (no per-cycle re-map, no per-cycle re-link). Where the
    // image runtime cannot map (a non-Linux lane — §2.5.2 defers the dual
    // map to W18), the degradation stays the honest one the plan names for
    // platform refusals (R3's shape): every covered unit takes the stock
    // path instead — never a faked link, never a silent claim.
    let mut image = covered.image.take();
    let mut state = RunState::new(pool, fe_cap, &slice);

    loop {
        harvest(pass, records, arena, &mut slice, &mut *pool, &mut state)?;
        // 3. Advance the gates until nothing more opens (a commit may
        //    open a dependent's CG gate, whose resolve opens the next
        //    unit's FE gate, and so on down the cascade).
        let mut progressed = true;
        while progressed {
            progressed = false;
            for position in 0..slice.len() {
                progressed |= advance_unit(pass, records, arena, &mut slice, position, &mut state)?;
            }
        }
        dispatch_ready(pass, &mut *pool, &jobserver, &mut slice, &mut state)?;

        // 5. Termination.
        if slice.iter().all(|unit| unit.stage == Stage::Done) {
            // W100: a stock-demand build (`smelt test`'s harness link) owes
            // every covered unit a stock re-invocation even when the reuse
            // gate closed it — a reused covered unit's artifact of record
            // is the ingot-link table and its restored rlib carries no
            // object code, so a harness that links rlibs cannot use it.
            // The wave-end resolution never ran because the loop breaks
            // here, so the flip runs now: a flipped unit leaves Done and
            // the gate re-invokes it stock like any other.
            if pass.request.stock_demand
                && slice
                    .iter()
                    .any(|unit| unit.stage == Stage::Done && unit.covered == Some(true))
                && resolve_covered_pending(
                    pass,
                    records,
                    &mut slice,
                    &mut image,
                    &mut covered.linked,
                    &mut state,
                )
            {
                continue;
            }
            break;
        }
        if state.is_idle() {
            // §5 W46: the FE wave may end with covered units still parked
            // (the FeCommitted arm refused their CG). Every attempt has
            // landed — resolve each parked unit's decision now: the linked
            // ingots close it, or the stock-bound downstream queues its
            // measured re-invocation. `false` here means a real stall, and
            // the refusal below names it.
            if resolve_covered_pending(
                pass,
                records,
                &mut slice,
                &mut image,
                &mut covered.linked,
                &mut state,
            ) {
                continue;
            }
            let stuck: Vec<String> = slice
                .iter()
                .filter(|unit| unit.stage != Stage::Done)
                .map(|unit| format!("{}::{}", unit.package, unit.name))
                .collect();
            return Err(DriverError::Io(format!(
                "the scheduler stalled with unplaced units: {}",
                stuck.join(", ")
            )));
        }
    }

    // §5 W59: the cycle's mixed-tier units link their covered ingots into
    // the shared dev image after the stock CG harvests landed (the rlib
    // stays the artifact of record). The pass runs once per cycle, over
    // the units the wave-end covered resolution did not already bind.
    resolve_mixed_units(
        pass,
        records,
        &mut slice,
        &mut image,
        &mut covered.linked,
        &mut state,
    )?;

    // The pool's shutdown belongs to the session that owns it (§5 W45):
    // the one-shot `run_build` shuts its pool down after the report; the
    // resident build session keeps the workers warm across cycles and
    // shuts down at session close.
    // The durability checkpoint the per-front-end flips deferred (§2.2.1:
    // "no lock and no sync"): one msync at the build's end, after which
    // the generation is crash-safe per INV-05's recovery.
    arena.flush()?;
    for unit in &slice {
        if let Some(run) = &unit.fe_run {
            state.trace.runs.push(run.clone());
        }
        if let Some(run) = &unit.cg_run {
            state.trace.runs.push(run.clone());
        }
    }
    state.trace.runs.sort_by_key(|run| run.commit_us);
    let outcomes: BTreeMap<usize, UnitOutcome> = slice
        .iter()
        .map(|unit| {
            (
                unit.graph_index,
                unit.outcome.clone().expect("every unit resolved"),
            )
        })
        .collect();
    commit_settled_pairs(arena, &slice)?;
    let unit_records: Vec<UnitRecord> = slice
        .iter()
        .map(|unit| unit.record.clone().expect("every unit resolved"))
        .collect();
    // The image rides back to the session that owns it (W55): the next
    // cycle's covered closes link into the bindings this pass published.
    covered.image = image;
    Ok(BuildAnswer {
        outcomes,
        unit_records,
        trace: state.trace,
        worker_timings: std::mem::take(&mut state.worker_timings),
        already_built: !pass.prior_by_unit.is_empty() && !state.dispatched_any,
    })
}

/// The W50 settle's arena re-commit, deferred to the cycle's end:
/// mid-build the §2.3.6 overlap serves consumers from the FE attempt's
/// generation through the live metadata address, and a settled copy
/// written mid-build would mix generations across the metadata chain
/// (the E0460 the four-worker cascade fixture surfaces: a consumer's
/// attempt reading a settled dep beside an intermediate crate's
/// attempt generation). After the last session closed the settled pair
/// is the only view left — the addresses re-point at it, the W08
/// post-build contract holds (the arena carries the committed pair),
/// and the next cycle's serves read the settled generation.
fn commit_settled_pairs(arena: &mut MappedStore, slice: &[SliceUnit]) -> Result<(), DriverError> {
    let mut settled = 0usize;
    for unit in slice {
        let rebuilt = unit.outcome.as_ref().is_some_and(|outcome| outcome.rebuilt);
        if !rebuilt {
            continue;
        }
        let Some(record) = &unit.record else {
            continue;
        };
        let Some((rmeta_path, _)) = record
            .outputs
            .iter()
            .find(|(path, _)| path.extension().is_some_and(|ext| ext == "rmeta"))
        else {
            continue;
        };
        let Ok(bytes) = fs::read(rmeta_path) else {
            continue;
        };
        if bytes.first_chunk::<4>() != Some(&RMETA_MAGIC) {
            continue;
        }
        let rlib = rmeta_path.with_extension("rlib");
        if arena
            .insert(metadata_key(&rlib), Tag::Metadata.pack(false), &bytes)
            .is_ok()
        {
            settled += 1;
        }
    }
    if settled > 0 {
        arena.commit().map_err(DriverError::from)?;
    }
    Ok(())
}

/// Harvest delivered outcomes (the bounded wait keeps the mid-flight
/// `.rmeta` probes running while workers compile), then commit any
/// mid-flight FE whose `.rmeta` reads stable — the phase boundary is the
/// commit, unlocking dependents before the attempt's tail finishes
/// (§2.3.6).
fn harvest(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    arena: &mut MappedStore,
    slice: &mut [SliceUnit],
    pool: &mut Pool,
    state: &mut RunState,
) -> Result<(), DriverError> {
    // The bounded wait keeps a mid-flight `.rmeta` probe cadence; a
    // harvest with nothing in flight has nothing to wait for.
    let tick = if state.inflight.iter().any(Option::is_some) {
        POLL_TICK
    } else {
        Duration::ZERO
    };
    while let Some((slot, outcome)) = pool.poll(tick) {
        let Some(in_flight) = state.inflight[slot].take() else {
            // A report for work this coordinator already re-queued:
            // §2.3.2 — the re-run owns the outcome, the stale one is
            // discarded.
            continue;
        };
        process_outcome(
            pass,
            records,
            arena,
            slice,
            pool,
            state,
            Delivered {
                slot,
                in_flight,
                outcome,
            },
        )?;
    }
    for slot_state in &mut state.inflight {
        let Some(in_flight) = slot_state else {
            continue;
        };
        if in_flight.pending.phase != NodePhase::Fe || in_flight.fe_committed {
            continue;
        }
        let position = in_flight.pending.position;
        let rmeta_path = in_flight.pending.rmeta_of_job().to_path_buf();
        if try_commit_metadata(arena, pass, &mut slice[position], in_flight, &state.base)? {
            in_flight.fe_committed = true;
            // The FE window closes: the grant releases (§2.1).
            in_flight.grant = None;
            record_poll_commit(
                &mut state.trace,
                slice,
                position,
                &rmeta_path,
                PollBoundary::Poll,
            );
        }
    }
    Ok(())
}

/// Place ready nodes into slot deques (FE only on P; CG prefers E), then
/// dispatch: an idle slot pops its own deque, else steals from another
/// slot's tail (§2.3.6, D-10).
/// Return a dispatchable node to its slot's deque top and end the
/// dispatch round: the cap-honoring yield the drive loop needs (see the
/// dispatch site's §2.1 comment). The node rides again once a harvest
/// frees a token.
fn requeue_pending(state: &mut RunState, slot: usize, pending: Pending) {
    state.slots[slot].queue.push(pending);
    state.slots[slot].parked += 1;
}

fn dispatch_ready(
    pass: &BuildPass<'_>,
    pool: &mut Pool,
    jobserver: &Jobserver,
    slice: &mut [SliceUnit],
    state: &mut RunState,
) -> Result<(), DriverError> {
    place_ready(
        &mut state.ready_fe,
        NodePhase::Fe,
        &mut state.slots,
        &mut state.fe_cursor,
        |position| fe_job(pass, position),
    );
    place_ready(
        &mut state.ready_cg,
        NodePhase::Cg,
        &mut state.slots,
        &mut state.cg_cursor,
        |position| cg_job(pass, position),
    );
    // W107: the slots the round is about to feed spawn together, so the
    // sysroot dylib load each worker pays overlaps instead of chaining
    // behind the previous slot's dispatch.
    let queued: usize = state.slots.iter().map(|slot| slot.queue.len()).sum();
    if queued > 0 {
        pool.prewarm(queued)?;
    }
    for slot in 0..state.slots.len() {
        while state.inflight[slot].is_none() {
            let Some(pending) = take_work(&mut state.slots, slot) else {
                break;
            };
            // §2.1: the FE-token budget is a hard cap on concurrent
            // front-ends, and this loop's caller harvests the FE windows
            // whose commits free tokens — a dispatch that would block on
            // the budget yields the node back to its deque and returns
            // to the harvest, instead of deadlocking the pool against
            // its own cap. The all-P pool at workers past the core
            // budget (the W14 witness shape: four P slots, a two-token
            // budget on a 2-core host, three layer-0 front-ends ready at
            // once) wedged here on the blocking acquire: the drive loop
            // never reached its harvest, the in-flight windows never
            // released their grants, and the third acquire slept
            // forever.
            let grant = if pending.phase == NodePhase::Fe {
                if let Some(grant) = jobserver.try_acquire(1) {
                    Some(grant)
                } else {
                    requeue_pending(state, slot, pending);
                    return Ok(());
                }
            } else {
                None
            };
            state.dispatched_any = true;
            let position = pending.position;
            let phase = pending.phase;
            let class = state.slots[slot].class;
            // §2.3.1: the backend registry is a process-global hazard (the
            // "single `dlopen`'d backend" of the plan's §2.3.1 list) — a
            // session that answered without the plugin caches the default
            // backend for the whole process, and a later
            // `-Zcodegen-backend` attempt in that process would silently
            // compile stock. Every plugin attempt therefore lands on a
            // fresh process, the same fresh-process rule the fallback path
            // already applies to its re-invocation.
            if pending.job.plugin.is_some() && !pool.is_fresh(slot) {
                pool.retire(slot);
            }
            // §2.3.2: a slot that cannot take the job fails the pass —
            // the respawn already ran twice inside `send`.
            pool.send(slot, &pending.job)?;
            record_dispatch(&mut slice[position], position, phase, class, &state.base);
            state.inflight[slot] = Some(InFlight {
                pending,
                grant,
                rmeta_len: None,
                rmeta_key: None,
                fe_committed: false,
            });
        }
    }
    Ok(())
}

/// One worker slot's local run queue (§2.3.6, D-10): the Chase-Lev deque
/// this slot's dispatch pops from its bottom, and the stealer the other
/// slots' idle dispatches take from the tail. There is no global queue.
struct Slot {
    class: Class,
    queue: crossbeam_deque::Worker<Pending>,
    stealer: crossbeam_deque::Stealer<Pending>,
    parked: usize,
}

impl Slot {
    fn new(class: Class) -> Self {
        let queue = crossbeam_deque::Worker::new_lifo();
        let stealer = queue.stealer();
        Self {
            class,
            queue,
            stealer,
            parked: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.parked == 0
    }
}

/// The per-unit slice the scheduler drives: positions, the two gate sets
/// (§2.3.6's edge rule), and clean state.
fn build_slice(pass: &BuildPass<'_>) -> Vec<SliceUnit> {
    let units = pass.graph.units();
    let position_of: BTreeMap<usize, usize> = pass
        .slice_units
        .iter()
        .enumerate()
        .map(|(position, &index)| (index, position))
        .collect();
    pass.slice_units
        .iter()
        .map(|&index| {
            let unit = &units[index];
            // §1.4's slice scope: only the scheduled units carry edges; any
            // other dep is outside this pass, as in the serial slice this
            // scheduler supersedes.
            let fe_deps: Vec<usize> = unit
                .deps
                .iter()
                .filter_map(|dep| position_of.get(dep).copied())
                .collect();
            SliceUnit {
                graph_index: index,
                package: unit.package.clone(),
                name: unit.name.clone(),
                disambiguator: pass
                    .unit_disambiguators
                    .get(&index)
                    .cloned()
                    .unwrap_or_default(),
                unit_key: unit.key,
                profile: unit.profile,
                kind: unit.kind,
                fe_deps: fe_deps.clone(),
                cg_deps: fe_deps,
                stage: Stage::Waiting,
                fe_queued: false,
                cg_queued: false,
                metadata: None,
                rlib_key: None,
                record: None,
                outcome: None,
                covered: None,
                fe_run: None,
                cg_run: None,
            }
        })
        .collect()
}

/// One unit's gate pass: queue the FE when its metadata gate opens (the
/// plan's §2.3.6 edge rule: "FE of a unit gates on the metadata of each
/// dependency, never on its codegen" — running the reuse decision on the
/// way), queue the CG when the FE committed and the dependency rlibs
/// resolved. Returns whether anything changed, so the caller can cascade.
fn advance_unit(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    arena: &mut MappedStore,
    slice: &mut [SliceUnit],
    position: usize,
    state: &mut RunState,
) -> Result<bool, DriverError> {
    let prior = pass.prior_by_unit.get(&slice[position].unit_key).copied();
    // Every unit's CG waits for its dependencies' CG harvests: the
    // record's `deps` read-list folds each dependency's rlib key
    // (`assemble_current` reads `slice[dep].rlib_key`), so a harvest that
    // ran ahead of a dependency's would record a read-list the next
    // generation can never explain — the spurious-rerun shape the reuse
    // decision exists to prevent (§3.6 invariant 1: a key missing an
    // input is a bug). The FE gate is `fe_deps` alone for the PLUGIN
    // build — the R1 ruling: the Waiting arm's former `fe_open && cg_open`
    // conjunction made the FE wait for its dependency's CODEGEN, the exact
    // over-synchronization §2.3.6 forbids, and the reason the overlap
    // witness could never fire (the trace recorded fully serialized
    // cascades). The joint-harvest hazard the conjunction guarded — a
    // `(Fe, Ok)` session completing while its dependencies' rlibs are
    // still in flight — is answered at the harvest, not the gate: that arm
    // defers to the CG re-invocation when `cg_open` does not hold (see
    // `process_outcome`).
    //
    // The NO-PLUGIN build's FE gate keeps the dependency CG wait, and the
    // W39 debt rerun proved why it must: a joint session reads dep rlibs
    // from DISK, and the same stock session emits two metadata artifacts
    // whose SVHs differ — the standalone `.rmeta` (emitted before codegen
    // finalizes the symbol CRCs) and the rlib's embedded metadata (after).
    // The c000 pair `…3bba12c` vs `…2894992c` came from ONE session. A
    // dependent dispatched on the mid-flight commit resolved the dep from
    // the metadata container (`…a12c`-class bytes) while a later sibling,
    // dispatched after the real rlib landed, resolved `…992c`-class bytes
    // — rustc's `found crates c000 and c000 with colliding StableCrateId
    // values` at width ≥ 2, and the cross-checkout byte-identity rows
    // failing on which race each checkout won. The plugin build's early
    // start is unharmed: its FE attempt resolves through the §2.3.4
    // bridge (arena-served bytes; the attempt falls back and leaves no
    // artifact) and its CG re-invocation already gates on the
    // dependencies' rlibs (`cg_open`).
    let joint = pass.plugin.is_none();
    let fe_open = slice[position]
        .fe_deps
        .iter()
        .all(|&dep| slice[dep].stage == Stage::FeCommitted || slice[dep].stage == Stage::Done)
        && (!joint
            || slice[position]
                .fe_deps
                .iter()
                .all(|&dep| slice[dep].rlib_key.is_some()));
    let cg_open = slice[position]
        .cg_deps
        .iter()
        .all(|&dep| slice[dep].rlib_key.is_some());
    match slice[position].stage {
        Stage::Waiting => {
            // W37: a bin unit is CG-only. Nothing gates on a bin's metadata
            // (a bin crate has no exportable metadata — rustc's metadata
            // emit for `--crate-type=bin` is an empty file), so the bin
            // skips the FE phase and the §2.4.1 plugin attempt entirely:
            // its stock link dispatches as soon as its dependencies' rlibs
            // land. The reuse decision runs the same gate the libs run —
            // the recorded reads must still explain the current inputs and
            // the executable must verify by content — and the named
            // boundary holds: bin hot-patch (a body-GOT executor for a
            // linked binary) is not faked here; the dev-image executor
            // stays the lib path.
            if slice[position].kind == TargetKind::Bin {
                if !cg_open || slice[position].cg_queued {
                    return Ok(false);
                }
                if let Some(prior) = prior {
                    let gate_started = std::time::Instant::now();
                    restore_rlib_from_cas(records, prior, &slice[position], pass.out_dir)?;
                    let current = assemble_current(pass, slice, position);
                    if reuse_is_clean(pass, prior, &slice[position], &current) {
                        resolve_reuse(pass, slice, position, prior, current, &state.base);
                        gate_reuse_row(gate_started);
                        return Ok(true);
                    }
                    gate_reuse_row(gate_started);
                }
                // The bin is stale: its executable must never answer again.
                let exe = slice[position].rlib_path(pass.out_dir);
                let _ = fs::remove_file(&exe);
                slice[position].cg_queued = true;
                state.ready_cg.push_back(position);
                return Ok(true);
            }
            if !fe_open || slice[position].fe_queued {
                return Ok(false);
            }
            if let Some(prior) = prior {
                let gate_started = std::time::Instant::now();
                // The W09 fold-transient root cause (the "spurious
                // same-layer reds" the §4.1 warm-edit row refused to
                // record): the FE/CG harvest race and the mid-flight
                // metadata container can leave a different artifact at the
                // rlib path than the one harvest content-addressed into the
                // CAS, so a content check against the path would fail
                // spuriously and rebuild a unit whose inputs never moved.
                // Restore the real rlib from the CAS (it is content-
                // addressed there at harvest) before the reuse gate vouches
                // it, so the path always carries the artifact of record.
                restore_rlib_from_cas(records, prior, &slice[position], pass.out_dir)?;
                let current = assemble_current(pass, slice, position);
                if reuse_is_clean(pass, prior, &slice[position], &current) {
                    resolve_reuse(pass, slice, position, prior, current, &state.base);
                    gate_reuse_row(gate_started);
                    return Ok(true);
                }
                gate_reuse_row(gate_started);
            }
            // §1.4 2c: "if a build/run command arrives, its front-end is
            // already done." The reuse gate consults the speculation
            // records before it dispatches a front-end — the record the
            // watch session committed beside its head pointer, vouched
            // against the build's current inputs.
            if serve_speculated_fe(pass, records, arena, slice, position, &state.base)? {
                return Ok(true);
            }
            // The unit is stale: its prior outputs must never answer again.
            // Removing them before the FE attempt also anchors the
            // mid-flight `.rmeta` stability probe at absence — a probe
            // that compared against the prior build's file would commit
            // its stale bytes (the INV-02 under-invalidation trap). The
            // warm serve above never reaches this removal: the bytes it
            // adopts are the speculated session's, vouched by the record's
            // content keys, not the prior build's.
            let rlib = slice[position].rlib_path(pass.out_dir);
            let rmeta = rmeta_of(&rlib);
            let _ = fs::remove_file(&rlib);
            let _ = fs::remove_file(&rmeta);
            // §5 W46: a stale covered unit's old ingot-link artifact must
            // never survive into the new generation — the attempt re-emits
            // and the gate re-links, or the stock fallback takes the path
            // back. An absent file is a no-op (a stock-only history).
            let ingot_link = slice[position].ingot_link_path(pass.out_dir);
            let _ = fs::remove_file(&ingot_link);
            slice[position].fe_queued = true;
            state.ready_fe.push_back(position);
            Ok(true)
        }
        Stage::FeCommitted => {
            if !cg_open || slice[position].cg_queued {
                return Ok(false);
            }
            // The joint build's lib units never run a CG node: their one
            // FE session is the whole compile, harvested at its own
            // outcome (the `(Fe, Ok)` joint arm in `process_outcome`). A
            // CG re-invocation would compile the unit a second time and
            // write a second artifact over the first at the same path —
            // the race the W39 debt rerun proved (see `fe_job`'s doc).
            if joint {
                return Ok(false);
            }
            // §5 W46: a fully covered unit parks instead of queuing the
            // stock re-invocation. Its CG decision resolves at the FE
            // wave's end (`resolve_covered_pending`): covered units whose
            // downstream carries no stock-bound consumer close as
            // covered-done — the linked ingots are their artifact of
            // record (the W16 gate) — and the rest queue the measured
            // §2.4.5 re-invocation their consumers demand. The telemetry
            // lands with the attempt's OUTCOME (the backend's evidence
            // writes run at the codegen boundary, after the mid-flight
            // metadata commit this stage may already ride), so a unit
            // whose attempt is still in flight waits here rather than
            // queueing a CG its coverage would have skipped.
            if slice[position].covered.is_none()
                && state.inflight.iter().any(|slot| {
                    slot.as_ref().is_some_and(|in_flight| {
                        in_flight.pending.position == position
                            && in_flight.pending.phase == NodePhase::Fe
                    })
                })
            {
                return Ok(false);
            }
            if slice[position].covered == Some(true) {
                return Ok(false);
            }
            slice[position].cg_queued = true;
            state.ready_cg.push_back(position);
            Ok(true)
        }
        Stage::Done => Ok(false),
    }
}

/// The unit's full read-list at this instant: the ingested sources, the
/// dependency rlib keys, the dependency metadata keys the bridge serves
/// from the arena (§2.3.4, W08), and the link/flags groups (§2.1). The
/// `Flags` group carries the request's extra rustc flags; `Link`, the
/// target name.
fn assemble_current(pass: &BuildPass<'_>, slice: &[SliceUnit], position: usize) -> ReadList {
    let unit = &slice[position];
    let mut current = ReadList::new();
    for (_, key) in &pass.unit_sources[&unit.graph_index] {
        current.push(Group::Source, *key);
    }
    // §3.1 W34: a consumer crate's read-list folds the content keys of the
    // proc-macro dylibs it depends on, under `Source` — the macro the
    // consumer expands is a read the result key must fold in (§3.1 "every
    // read ... becomes part of the result's key"). The dylib's path joins
    // the `--extern` table in `dep_pairs_of`; the content key joins here.
    if let Some(macro_reads) = pass.unit_macro_reads.get(&unit.graph_index) {
        for &key in macro_reads {
            current.push(Group::Source, key);
        }
    }
    for &dep in &unit.cg_deps {
        if let Some(key) = slice[dep].rlib_key {
            current.push(Group::Deps, key);
        }
        if let Some((_, key)) = &slice[dep].metadata {
            current.push(Group::Deps, *key);
        }
    }
    let mut joined_args = Vec::new();
    for arg in &pass.request.flags {
        joined_args.extend_from_slice(arg.as_bytes());
        joined_args.push(b'\n');
    }
    // W40: the resolved feature set rides the `Flags` group in the exact
    // spelling `rustc_args` gives the argv — `--cfg feature="…"` per
    // enabled feature — so a record whose feature coverage dropped (the
    // shape a unit key that forgets features would leave behind) is a
    // stale-output violation the read-list diff detects even when the unit
    // key survived.
    let unit_features = &pass.graph.units()[unit.graph_index].features;
    for feature in unit_features {
        // The same two-token spelling `rustc_args` gives the argv, hashed
        // together — the coverage and the compile cannot drift apart.
        let cfg = format!("--cfg\nfeature=\"{feature}\"");
        joined_args.extend_from_slice(cfg.as_bytes());
        joined_args.push(b'\n');
    }
    // The compile's `--edition` rides the Flags group (W35): the edition is
    // a compiler flag the record must cover, and for a registry-resolved
    // unit (W36) it is a build-time resolution — the cache-tree manifest's
    // declaration — so the read-list pins it beyond the ingest-time unit
    // key.
    let edition = pass.graph.units()[unit.graph_index].edition;
    let edition_bytes = [edition.code()];
    let flags_key = Key::domain("smelt flags 1", &[&joined_args, &edition_bytes]);
    let link_key = Key::domain("smelt link 1", &[unit.name.as_bytes()]);
    current.push(Group::Link, link_key);
    current.push(Group::Flags, flags_key);
    current
}

/// Fold one reuse decision's gate time into the breakdown row (§5 W43):
/// the restore ladder's rung, the read-list explain, and the content vouch
/// the gate ran for one unit — whether it resolved or fell through to a
/// dispatch. The `content_hash` counter inside carries the hashed bytes.
fn gate_reuse_row(started: Instant) {
    smelt_cas::stats::add_us(
        smelt_cas::stats::REUSE_GATE,
        smelt_cas::stats::elapsed_us(started.elapsed()),
    );
    smelt_cas::stats::bump(smelt_cas::stats::REUSE_GATE);
}

/// Restore the unit's real rlib from the CAS before the reuse gate vouches
/// it (§1.4 build step 1, the W09 fold-transient fix). The FE/CG harvest
/// race and the mid-flight metadata container can leave a *different*
/// artifact at the rlib path than the one harvest content-addressed into
/// the CAS — a dependent's FE may have materialized the container there, or
/// the FE's `--emit=link,metadata` rlib may sit where the CG's `--emit=link`
/// rlib was expected — so a content check against a *present but drifted*
/// path would fail spuriously and rebuild a unit whose inputs never moved
/// (the "spurious same-layer reds" the §4.1 warm-edit row refused to
/// record). The CAS holds the artifact of record under the prior rlib key;
/// restoring it to a *present but drifted* path makes the reuse gate's
/// content check deterministic. An *absent* rlib is the honest staleness
/// signal (a deleted output, a generation gap) and is left to force the
/// rebuild the staleness owes — the restore never masks a missing artifact.
fn restore_rlib_from_cas(
    records: &FileStore,
    prior: &UnitRecord,
    unit: &SliceUnit,
    out_dir: &Path,
) -> Result<(), DriverError> {
    let started = std::time::Instant::now();
    // §5 W46: the vouched artifact is the record's own primary output —
    // the stock rlib when one exists, the ingot-link binding table for a
    // covered unit. An absent entry restores nothing (a covered unit's
    // first cycle has no rlib by design).
    let Some((artifact, prior_key)) = primary_artifact_of(prior, unit, out_dir) else {
        return Ok(());
    };
    let needs_restore =
        artifact.is_file() && fs::read(&artifact).is_ok_and(|bytes| Key::of(&bytes) != prior_key);
    if needs_restore && let Some((_, bytes)) = records.get(&prior_key).map_err(DriverError::from)? {
        fs::write(&artifact, &bytes)
            .map_err(|error| io_error("the rlib restore failed", &error))?;
        smelt_cas::stats::add_bytes(smelt_cas::stats::RLIB_RESTORE, bytes.len() as u64);
    }
    smelt_cas::stats::add_us(
        smelt_cas::stats::RLIB_RESTORE,
        smelt_cas::stats::elapsed_us(started.elapsed()),
    );
    smelt_cas::stats::bump(smelt_cas::stats::RLIB_RESTORE);
    Ok(())
}

/// The covered unit's primary artifact of record, from its own record's
/// outputs: the stock rlib entry when one exists, else the ingot-link
/// entry the W46 gate exported. The reuse machinery vouches whichever one
/// the unit's record carries — both are content-addressed at harvest.
fn primary_artifact_of(
    prior: &UnitRecord,
    unit: &SliceUnit,
    out_dir: &Path,
) -> Option<(PathBuf, Key)> {
    let rlib = unit.rlib_path(out_dir);
    let from_outputs = |path: &Path| {
        prior
            .outputs
            .iter()
            .find(|(recorded, _)| recorded.as_path() == path)
            .map(|(path, key)| (path.clone(), *key))
    };
    from_outputs(&rlib).or_else(|| from_outputs(&unit.ingot_link_path(out_dir)))
}

/// The §5 W46 coverage telemetry, vouched (INV-01): the unit's attempt is
/// fully covered only when the plugin's evidence store carries, for THIS
/// attempt,
///
/// 1. the covered-emit record (`Tag::CoveredEmit`) naming the identity
///    derivation the emit was derived alongside,
/// 2. the live identity record (`Tag::Identity`) whose content key
///    matches it — the identity re-encodes deterministically, so its key
///    moves when the source moved, and a stale index (an emit from an
///    older derivation) fails this vouch,
/// 3. the ingot index (`Tag::IngotIndex`) itself.
///
/// The store opens through the cycle's evidence view (W55): one open per
/// cycle unless a writer grew the file past the held snapshot — the
/// grown-file discipline the per-probe open applied, scoped so a warm
/// cycle's `evidence_open` counts the dirty unit only. The open edge is
/// the gate's own cost — accounted under `EVIDENCE_OPEN`, never the
/// structural `store_open` the resident-path detector guards (the W45
/// invariant and the W46 gate compose: the detector's teeth stay on the
/// arena/records re-open the plan root-caused).
fn covered_vouch(
    pass: &BuildPass<'_>,
    crate_name: &str,
    evidence: &mut EvidenceView,
) -> Result<bool, DriverError> {
    let Some(store) = evidence.get(pass.evidence_path) else {
        return Ok(false);
    };
    let Some((emit_tag, emit_bytes)) = store
        .get(&covered_emit_key(crate_name))
        .map_err(DriverError::from)?
    else {
        return Ok(false);
    };
    if !matches!(Tag::unpack(emit_tag), Some((Tag::CoveredEmit, _))) || emit_bytes.len() != 32 {
        return Ok(false);
    }
    let Some((identity_tag, identity_bytes)) = store
        .get(&crate_identity_key(crate_name))
        .map_err(DriverError::from)?
    else {
        return Ok(false);
    };
    if !matches!(Tag::unpack(identity_tag), Some((Tag::Identity, _))) {
        return Ok(false);
    }
    let identity_key = Key::of(&identity_bytes);
    if identity_key.as_bytes().as_slice() != emit_bytes.as_slice() {
        return Ok(false);
    }
    let Some((index_tag, _)) = store
        .get(&crate_ingot_index_key(crate_name))
        .map_err(DriverError::from)?
    else {
        return Ok(false);
    };
    Ok(matches!(Tag::unpack(index_tag), Some((Tag::IngotIndex, _))))
}

/// Close one covered unit as covered-done (§5 W46): link the attempt's
/// emitted ingots through the REAL W16 seam
/// ([`smelt_image::link_crate_ingots`] over a fresh dev image — the same
/// edge the run session consumes), export the binding table as the
/// unit's artifact of record beside the rlib's would-be path, and close
/// the unit on that record. No stock CG node ever dispatches for it.
/// The covered close (§5 W46): one parked covered unit's artifact-of-record
/// settle and the unit's CG run row for the trace. On this path the CG half
/// of the §2.3.6 lifecycle is the resolution itself — the coordinator's own
/// link, no worker, no dispatch — and the row's window is the link's real
/// span (`dispatched = false`, the row vocabulary `resolve_reuse`'s CG
/// answer established). The audit reads it as the dependency's CG commit in
/// the `A.CG ∥ B.FE` overlap loop: without it a fully covered closure
/// carried no CG rows at all and the W14 witness found no overlap to
/// assert on.
fn harvest_covered_unit(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    slice: &mut [SliceUnit],
    position: usize,
    image: &mut Image,
    evidence: &FileStore,
    base: &Instant,
) -> Result<(), DriverError> {
    let started = std::time::Instant::now();
    let opened_us = u64::try_from(base.elapsed().as_micros()).unwrap_or(u64::MAX);
    let (package, name, unit_key, kind, profile, graph_index) = {
        let unit = &slice[position];
        (
            unit.package.clone(),
            unit.name.clone(),
            unit.unit_key,
            unit.kind,
            unit.profile,
            unit.graph_index,
        )
    };
    // The REAL image link over the plugin's evidence store: the index the
    // gate vouched names the emitted set; every ingot is fetched, vouched
    // against its key, and linked callees-first into the CYCLE'S SHARED
    // dev image — one reservation per build cycle, crates closing in
    // schedule order (deps first), so a cross-crate call's relocation
    // patches against the dependency's already-published GOT entry (the
    // run session's crate-order discipline, now the build path's). W55:
    // the store rides the cycle's evidence view (the one open the vouch
    // paid), and the link is the version-move form — a resident image
    // carrying the unit's OLDER emit under the same symbol hot-patches
    // (the fresh emit is the live version), never a Conflict refusal on
    // the unit's own ride.
    let link = smelt_image::link_crate_ingots_ride(evidence, image, &name).map_err(|error| {
        DriverError::Io(format!(
            "the covered unit {package}::{name}'s ingot link failed: {error}"
        ))
    })?;
    smelt_cas::stats::bump(smelt_cas::stats::INGOT_LINK);
    let bytes = smelt_image::encode_crate_link(&link);
    let artifact = slice[position].ingot_link_path(pass.out_dir);
    fs::write(&artifact, &bytes)
        .map_err(|error| io_error("the ingot-link artifact failed to write", &error))?;
    let output_key = Key::of(&bytes);
    records
        .insert(output_key, Tag::IngotLink.pack(false), &bytes)
        .map_err(DriverError::from)?;
    // The read-list is the coordinator's own assembly — the sources, the
    // deps' metadata keys, the flags and link groups. The unit's own
    // committed `.rmeta` pair rides the record's OUTPUTS (the attempt's
    // canonical metadata at the §2.3.4 address), never its read-list: the
    // read-list explains the unit's inputs, and the warm gate's fresh
    // assembly must reproduce it exactly for the no-op to answer.
    let current = assemble_current(pass, slice, position);
    let metadata = slice[position]
        .metadata
        .clone()
        .expect("the covered unit's attempt committed its metadata");
    let unit = &mut slice[position];
    // W46 completion: the covered close does NOT move the FE run row's
    // commit_us. The row's window is the §2.3.6 edge-rule contract —
    // dispatch → the metadata commit (`close_fe_run` set it at the
    // mid-flight observation the dependents' FE gates unlock on) — and the
    // audit reads exactly that edge: inflating it to the close's time made
    // every legitimately-gated dependent FE read as a `Race` violation (the
    // m6 stale-save leg's audit). The close's own cost rides the
    // `INGOT_LINK` phase row (bumped above), where the wave-end
    // resolution's spend belongs.
    let rmeta = (unit.rmeta_path(pass.out_dir), metadata.1);
    unit.record = Some(UnitRecord {
        package,
        name,
        unit_key,
        read_list: current,
        outputs: vec![(artifact.clone(), output_key), rmeta],
    });
    unit.outcome = Some(UnitOutcome {
        package: unit.package.clone(),
        name: unit.name.clone(),
        profile,
        kind,
        rlib: artifact,
        output_key,
        rebuilt: true,
    });
    // rlib_key stays None: it names a real stock rlib a stock CG session
    // binds from disk, and the covered unit's artifact of record is the
    // ingot link — a stock consumer's cg_open must NOT open on it (the
    // demand propagation flips this unit to the stock path instead).
    unit.stage = Stage::Done;
    // The covered close IS the unit's CG node on this path (§2.3.6): the
    // CG half of the lifecycle is the artifact-of-record settle above —
    // the image link, the CAS record, the stage flip — work the
    // coordinator runs itself, no worker, no dispatch. The trace records
    // it as the unit's non-dispatched CG run, the row vocabulary
    // `resolve_reuse` established for the reuse resolution's CG answer,
    // here carrying the link's real span. Without the row the covered
    // flow's CG phase was invisible to the trace's audit: a fully covered
    // closure carried no CG rows at all, the `A.CG ∥ B.FE` overlap loop
    // found no dependency commit to compare against, and the W14 witness
    // read `overlaps: []` on CORPUS-50 while the edge rule held (the
    // dependent's FE dispatched at the mid-flight metadata commit, before
    // this settle — the overlap the row now shows). The edge-rule checks
    // are untouched: they read dispatched rows, and this one is not.
    let settle_us = u64::try_from(base.elapsed().as_micros()).unwrap_or(u64::MAX);
    unit.cg_run = Some(SchedRun {
        unit: position,
        graph_index,
        package: unit.package.clone(),
        name: unit.name.clone(),
        phase: Phase::Cg,
        class: Class::E,
        start_us: opened_us,
        commit_us: settle_us,
        dispatched: false,
        joint: false,
        speculated: false,
        session_wall_us: None,
    });
    smelt_cas::stats::add_us(
        smelt_cas::stats::INGOT_LINK,
        smelt_cas::stats::elapsed_us(started.elapsed()),
    );
    Ok(())
}

/// The §5 W59 mixed-tier telemetry, vouched (INV-01): the mixed-emit
/// record is trusted only when it decodes, names the live identity
/// derivation's key, and the crate's partial ingot index stands beside
/// it. A stale record (an earlier derivation) or a missing identity/index
/// never vouches — the stock rlib stays the only artifact of record.
fn mixed_vouch(
    pass: &BuildPass<'_>,
    crate_name: &str,
    evidence: &mut EvidenceView,
) -> Result<bool, DriverError> {
    let Some(store) = evidence.get(pass.evidence_path) else {
        return Ok(false);
    };
    let Some((emit_tag, emit_bytes)) = store
        .get(&mixed_emit_key(crate_name))
        .map_err(DriverError::from)?
    else {
        return Ok(false);
    };
    if !matches!(Tag::unpack(emit_tag), Some((Tag::MixedEmit, _))) {
        return Ok(false);
    }
    let Ok(record) = MixedEmitRecord::decode(&emit_bytes) else {
        return Ok(false);
    };
    let Some((identity_tag, identity_bytes)) = store
        .get(&crate_identity_key(crate_name))
        .map_err(DriverError::from)?
    else {
        return Ok(false);
    };
    if !matches!(Tag::unpack(identity_tag), Some((Tag::Identity, _))) {
        return Ok(false);
    }
    if Key::of(&identity_bytes).as_bytes() != &record.identity() {
        return Ok(false);
    }
    let Some((index_tag, _)) = store
        .get(&crate_ingot_index_key(crate_name))
        .map_err(DriverError::from)?
    else {
        return Ok(false);
    };
    Ok(matches!(Tag::unpack(index_tag), Some((Tag::IngotIndex, _))))
}

/// Resolve the cycle's mixed-tier units (§5 W59): a unit whose
/// mixed-emit telemetry vouches against the live identity derivation
/// links its covered ingot set into the cycle's shared dev image through
/// the version-move mixed edge ([`smelt_image::link_crate_ingots_mixed_ride`]),
/// writes the binding table beside the stock rlib as the unit's extra
/// `lib<name>.ingot-link` output, and leaves the rlib first — the stock
/// artifact of record for downstream consumers. Both rebuilt and reused
/// units resolve here, so a fresh cycle maps the mixed bindings its
/// predecessors' records carry. A link that cannot hold degrades
/// honestly: nothing links, no artifact lands, and the stock rlib stays
/// the only artifact of record. The CG trace row already exists (the
/// dispatched stock harvest, or the reuse resolution's non-dispatched
/// row), so this pass stamps none.
fn resolve_mixed_units(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    slice: &mut [SliceUnit],
    image: &mut Option<Image>,
    linked: &mut HashSet<String>,
    state: &mut RunState,
) -> Result<(), DriverError> {
    let mut proved = Vec::new();
    for (position, unit) in slice.iter().enumerate() {
        if unit.kind == TargetKind::Bin || unit.stage != Stage::Done || linked.contains(&unit.name)
        {
            continue;
        }
        let name = unit.name.clone();
        if mixed_vouch(pass, &name, &mut state.evidence)? {
            proved.push((position, name));
        }
    }
    if proved.is_empty() {
        return Ok(());
    }
    map_ride_image(image, linked, true);
    let Some(mapped) = image.as_mut() else {
        return Ok(());
    };
    for (position, name) in proved {
        let started = std::time::Instant::now();
        let Some(evidence) = state.evidence.get(pass.evidence_path) else {
            return Ok(());
        };
        let Ok(link) = smelt_image::link_crate_ingots_mixed_ride(evidence, mapped, &name) else {
            continue;
        };
        let bytes = smelt_image::encode_crate_link(&link.link);
        let artifact = slice[position].ingot_link_path(pass.out_dir);
        if fs::write(&artifact, &bytes).is_err() {
            continue;
        }
        let output_key = Key::of(&bytes);
        records
            .insert(output_key, Tag::IngotLink.pack(false), &bytes)
            .map_err(DriverError::from)?;
        if let Some(record) = &mut slice[position].record
            && !record
                .outputs
                .iter()
                .any(|(path, _)| path.as_path() == artifact.as_path())
        {
            record.outputs.push((artifact, output_key));
        }
        smelt_cas::stats::add_us(
            smelt_cas::stats::INGOT_LINK,
            smelt_cas::stats::elapsed_us(started.elapsed()),
        );
        smelt_cas::stats::bump(smelt_cas::stats::INGOT_LINK);
        linked.insert(name);
    }
    Ok(())
}

/// The stock demand, propagated over the reverse schedule order (the
/// schedule is topo: deps sit at lower positions, so iterating from the
/// end resolves every dependent's demand before its dependency reads it).
/// A unit DEMANDS stock CG of its dependencies when it will run — or is
/// still going to run — its own: a bin, an uncovered attempt not yet
/// harvested, or a unit whose own demand is live.
fn propagate_stock_demand(slice: &[SliceUnit], children: &[Vec<usize>]) -> Vec<bool> {
    let mut demand = vec![false; slice.len()];
    for position in (0..slice.len()).rev() {
        let runs_stock =
            slice[position].kind == TargetKind::Bin || slice[position].covered == Some(false);
        let pending_stock_run = runs_stock && slice[position].stage != Stage::Done;
        demand[position] =
            pending_stock_run || children[position].iter().any(|&child| demand[child]);
    }
    demand
}

/// Resolve every covered unit's stock-CG decision at the FE wave's end
/// (§5 W46): when no front-end is in flight, every attempt has landed, so
/// each unit's downstream stock demand is finally known. A covered unit
/// closes as covered-done (the linked ingots are its artifact of record)
/// only when NO transitive consumer needs a stock artifact — any bin or
/// uncovered lib downstream keeps the unit's measured stock
/// re-invocation (its rlib is a live demand). The demand propagates over
/// the graph's reverse schedule order (deps first), so a chain of covered
/// units feeding one stock-bound consumer all re-invoke together. A
/// covered unit a PRIOR generation closed (the reuse resolution carried
/// its ingot-link record into this one) flips back to the stock path the
/// same way: its stale ingot-link artifact is removed, the stage resets,
/// and the CG re-invocation replaces the artifact of record. Returns
/// whether anything resolved: `false` means the stall is real.
///
/// W52 (§5): the decisions run in the slice's schedule order and the
/// inherited closes RIDE the cycle's binding table — each inherited
/// covered unit re-links its recorded ingot set into the cycle's fresh
/// dev image (the real [`smelt_image::link_crate_ingots`] edge) before a
/// parked dependent harvests, so a cross-crate call's relocation patches
/// against the dependency's published GOT entry across the warm cycles.
/// The artifact of record an inherited close exported stands untouched;
/// the re-link is the binding-table half of the ride.
/// The covered positions this resolution owes a decision: the parked
/// attempts (`FeCommitted`, covered) and the prior generations' covered
/// closes the reuse resolution carried in (`Done`, their record's
/// primary artifact is the ingot link — a stock rlib never landed for
/// them here).
fn covered_positions(pass: &BuildPass<'_>, slice: &[SliceUnit]) -> (Vec<usize>, Vec<usize>) {
    let parked: Vec<usize> = (0..slice.len())
        .filter(|&position| {
            slice[position].stage == Stage::FeCommitted && slice[position].covered == Some(true)
        })
        .collect();
    let inherited: Vec<usize> = (0..slice.len())
        .filter(|&position| {
            slice[position].stage == Stage::Done
                && slice[position].outcome.as_ref().is_some_and(|outcome| {
                    outcome.rlib == slice[position].ingot_link_path(pass.out_dir)
                })
        })
        .collect();
    (parked, inherited)
}

/// The inherited close's binding-table ride: the recorded ingot set
/// re-links into the cycle's shared image through the real
/// [`smelt_image::link_crate_ingots_ride`] edge (the W52 schedule-order
/// discipline, the W55 version-move form), accounted under `INGOT_LINK`
/// like the harvest's. The store rides the cycle's evidence view — the
/// open the vouch paid serves the whole resolution (W55's one-open
/// scope). Returns whether the ride held; a refusal — the link error —
/// is the honest R5 degradation the caller flips to stock.
fn relink_inherited_close(evidence: &FileStore, mapped: &mut Image, unit_name: &str) -> bool {
    let link_started = std::time::Instant::now();
    let link = smelt_image::link_crate_ingots_ride(evidence, mapped, unit_name);
    if link.is_ok() {
        smelt_cas::stats::add_us(
            smelt_cas::stats::INGOT_LINK,
            smelt_cas::stats::elapsed_us(link_started.elapsed()),
        );
        return true;
    }
    false
}

/// The dependents per slice position: the graph's dep edges reversed.
fn child_positions(pass: &BuildPass<'_>, slice: &[SliceUnit]) -> Vec<Vec<usize>> {
    let position_of: BTreeMap<usize, usize> = pass
        .slice_units
        .iter()
        .enumerate()
        .map(|(pos, &index)| (index, pos))
        .collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); slice.len()];
    for (position, unit) in slice.iter().enumerate() {
        for &dep in &pass.graph.units()[unit.graph_index].deps {
            if let Some(&dep_position) = position_of.get(&dep) {
                children[dep_position].push(position);
            }
        }
    }
    children
}

/// The cycle's shared dev image, mapped once at the first covered close
/// (held by the drive loop across the resolution's closes, so a
/// cross-crate call's relocation patches against the dependency's
/// already-published GOT entry). W55: the image RIDES the resident
/// session (the W45 pool precedent), so a warm cycle inherits the
/// bindings its predecessors published — `linked` names the units the
/// live image carries. Where the image runtime cannot map (a non-Linux
/// lane — §2.5.2 defers the dual map to W18), the degradation is the
/// honest one the plan names for platform refusals (R3's shape): every
/// covered unit takes the stock path instead — never a faked link,
/// never a silent claim. A freshly mapped image carries nothing: the
/// ride set rides the image, so it empties with it.
fn map_ride_image(image: &mut Option<Image>, linked: &mut HashSet<String>, need_image: bool) {
    if need_image
        && image.is_none()
        && let Ok(mapped) = smelt_image::dev_image_for(smelt_image::host_isa())
    {
        *image = Some(mapped);
        linked.clear();
    }
}

/// The stock flip (the decision loop's one-unit step): the stale
/// ingot-link artifact (an inherited close's) is removed and the CG
/// re-invocation becomes this generation's record. Guarded: a flipped
/// unit never flips twice (the decision loop reads `covered ==
/// Some(true)`). W46 completion: the flip does NOT queue the CG here —
/// the unit rides the same gate every CG dispatch rides
/// (`advance_unit`'s `FeCommitted` arm, `cg_open`), so a flipped unit's
/// stock re-invocation waits for its dependencies' rlibs exactly like any
/// stock unit. The immediate `ready_cg` push this replaces compiled a
/// flipped unit against a producer's rlib that had not landed yet — the
/// m8 bin shape (the app lib's re-invocation raced corelib's and rustc
/// refused `corelib required to be available in rlib format`) and the m6
/// audit's own `Race { unit, dep }` violation. The next gate pass queues
/// the re-invocation when its own gate opens; the stall handler re-runs
/// the resolution until the wave is decided.
fn flip_covered_to_stock(pass: &BuildPass<'_>, slice: &mut [SliceUnit], position: usize) -> bool {
    if slice[position].covered != Some(true) || slice[position].cg_queued {
        return false;
    }
    if slice[position].stage == Stage::Done {
        let ingot_link = slice[position].ingot_link_path(pass.out_dir);
        let _ = fs::remove_file(&ingot_link);
        slice[position].stage = Stage::FeCommitted;
    }
    slice[position].covered = Some(false);
    true
}

fn resolve_covered_pending(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    slice: &mut [SliceUnit],
    image: &mut Option<Image>,
    linked: &mut HashSet<String>,
    state: &mut RunState,
) -> bool {
    // The covered units this cycle owes a decision (the parked attempts
    // and the inherited closes).
    let (parked, inherited) = covered_positions(pass, slice);
    if parked.is_empty() && inherited.is_empty() {
        return false;
    }
    let children = child_positions(pass, slice);
    let demand = propagate_stock_demand(slice, &child_positions(pass, slice));
    // The stock flip: the stale ingot-link artifact (an inherited close's)
    // is removed and the CG re-invocation becomes this generation's
    // record. Guarded: a flipped unit never flips twice (the decision loop
    // reads `covered == Some(true)`). W46 completion: the flip does NOT
    // queue the CG here — the unit rides the same gate every CG dispatch
    // rides (`advance_unit`'s `FeCommitted` arm, `cg_open`), so a flipped
    // unit's stock re-invocation waits for its dependencies' rlibs exactly
    // like any stock unit. The immediate `ready_cg` push this replaces
    // compiled a flipped unit against a producer's rlib that had not
    // landed yet — the m8 bin shape (the app lib's re-invocation raced
    // corelib's and rustc refused `corelib required to be available in
    // rlib format`) and the m6 audit's own `Race { unit, dep }` violation.
    // The next gate pass queues the re-invocation when its own gate opens;
    // the stall handler re-runs this resolution until the wave is decided.
    let mut resolved = false;
    let flip_to_stock =
        |slice: &mut [SliceUnit], position: usize| flip_covered_to_stock(pass, slice, position);
    let need_image = parked
        .iter()
        .chain(inherited.iter())
        .any(|&position| !demand[position] && slice[position].stage != Stage::Done);
    map_ride_image(image, linked, need_image);
    if need_image && image.is_none() {
        for &position in parked.iter().chain(inherited.iter()) {
            resolved |= flip_to_stock(slice, position);
        }
        smelt_cas::stats::bump(smelt_cas::stats::INGOT_LINK);
        return resolved;
    }
    // W52: the decision order is the SCHEDULE order — the union of the
    // parked and inherited positions, sorted (the slice is topo, deps sit
    // at lower positions), so an inherited dependency is decided before a
    // parked dependent. The parked-then-inherited chain this replaces
    // broke the cycle's shared image on every warm cycle after a covered
    // close: a fresh build pass maps a FRESH image (the drive loop's
    // `image` starts `None`), a parked dependent's cross-crate calls
    // patch against the dependency's published GOT entries, and an
    // inherited dependency skipped its link — the dependent's harvest
    // refused (the R5 boundary), the flip cascaded, and the demand
    // re-propagation flipped the whole covered closure back to stock
    // (the m2_build_why warm-edit red, root-caused 2026-12-21).
    let mut decision_order: Vec<usize> = parked
        .iter()
        .copied()
        .chain(inherited.iter().copied())
        .collect();
    decision_order.sort_unstable();
    // Decide every covered unit in schedule order (a dependent's
    // read-list folds its deps' artifact keys, so a covered leaf closes
    // before its covered parent). A failed close — the R5 boundary the
    // v1 subset's long tail names: a body whose calls reach a symbol the
    // emitted set does not bind (an extern-C native, an item the image
    // link cannot carry) — degrades the unit to the measured stock path
    // and re-opens the propagation: its dependencies' rlibs become live
    // demands too, so the loop re-computes until stable. Correctness
    // first, never a half-linked artifact of record.
    loop {
        let demand = propagate_stock_demand(slice, &children);
        let mut flipped = false;
        for position in decision_order.iter().copied() {
            let unit = &slice[position];
            let needs_decision = unit.covered == Some(true) && !unit.cg_queued;
            if !needs_decision {
                continue;
            }
            // W46 completion: a build that carries the stock-artifact demand
            // (the `smelt test` flow — its harness sessions compile the
            // crates from real rlibs) flips every covered unit regardless of
            // the slice's own demand edges: the consumer that follows is not
            // a unit in this slice, so the propagation cannot see it.
            if demand[position] || pass.request.stock_demand {
                resolved |= flip_to_stock(slice, position);
                continue;
            }
            if unit.stage == Stage::Done {
                // W55: the inherited close's ARTIFACT stands (it verifies
                // by content — the reuse gate vouched it) and its
                // BINDINGS ride the cycle's shared image. When the live
                // image already carries the unit's recorded set (the
                // resident session's ride set — a predecessor cycle
                // linked it), the ride is the answer: no evidence open,
                // no re-link, the GOT entries are already mapped and
                // published for a parked dependent's cross-crate calls.
                // Otherwise (a fresh session's first cycle, a freshly
                // mapped image) the record's ingot set re-links through
                // the real [`smelt_image::link_crate_ingots_ride`] edge
                // over the cycle's ONE evidence view (the open the vouch
                // already paid when no writer grew the file since),
                // accounted under `INGOT_LINK` like the harvest's; the
                // artifact and the record stand untouched. A re-link
                // refusal is the honest R5 degradation: the recorded set
                // no longer links, the unit takes the stock path back,
                // and the demand re-propagates.
                if image.is_none() {
                    continue;
                }
                if linked.contains(&unit.name) {
                    continue;
                }
                let Some(evidence) = state.evidence.get(pass.evidence_path) else {
                    resolved |= flip_to_stock(slice, position);
                    flipped = true;
                    break;
                };
                let mapped = image.as_mut().expect("the image is open");
                smelt_cas::stats::bump(smelt_cas::stats::INGOT_LINK);
                if relink_inherited_close(evidence, mapped, &unit.name) {
                    linked.insert(unit.name.clone());
                    continue;
                }
                resolved |= flip_to_stock(slice, position);
                flipped = true;
                break;
            }
            let Some(mapped) = image.as_mut() else {
                continue;
            };
            // The dirty unit's harvest reads the evidence view too: the
            // FE session committed this attempt before the vouch ran, so
            // the held snapshot (or the one re-open at the vouch) is the
            // committed tip — no second open for the same bytes.
            let Some(evidence) = state.evidence.get(pass.evidence_path) else {
                smelt_cas::stats::bump(smelt_cas::stats::INGOT_LINK);
                resolved |= flip_to_stock(slice, position);
                flipped = true;
                break;
            };
            if let Err(error) = harvest_covered_unit(
                pass,
                records,
                slice,
                position,
                mapped,
                evidence,
                &state.base,
            ) {
                // The link refused: the unit's CG reaches outside the
                // emitted set. The stock path takes the unit back; the
                // next iteration re-propagates the demand to its
                // dependencies.
                smelt_cas::stats::bump(smelt_cas::stats::INGOT_LINK);
                let _ = error;
                resolved |= flip_to_stock(slice, position);
                flipped = true;
                break;
            }
            linked.insert(slice[position].name.clone());
            resolved = true;
        }
        if !flipped {
            break;
        }
    }
    resolved
}

/// The reuse decision (§1.4 build step 1): the prior read-list still
/// explains the current inputs, and the prior rlib verifies by content on
/// disk — the same test the serial slice ran, now on the scheduler's gate.
fn reuse_is_clean(
    pass: &BuildPass<'_>,
    prior: &UnitRecord,
    unit: &SliceUnit,
    current: &ReadList,
) -> bool {
    let vouched = primary_artifact_of(prior, unit, pass.out_dir);
    explain(&prior.read_list, current).is_clean()
        && vouched
            .is_some_and(|(path, key)| fs::read(&path).is_ok_and(|bytes| Key::of(&bytes) == key))
}

/// Resolve a reusable unit from its prior record: both phases answer
/// without a worker, the trace records zero-length reuse runs, and the
/// dependents fold the prior metadata pair (the arena address still
/// carries those bytes — the CG never rewrites the `.rmeta`).
fn resolve_reuse(
    pass: &BuildPass<'_>,
    slice: &mut [SliceUnit],
    position: usize,
    prior: &UnitRecord,
    current: ReadList,
    base: &Instant,
) {
    let now_us = u64::try_from(base.elapsed().as_micros()).unwrap_or(u64::MAX);
    let graph_unit = &pass.graph.units()[slice[position].graph_index];
    let rmeta = rmeta_of(&slice[position].rlib_path(pass.out_dir));
    // §5 W46: the vouched artifact is the record's primary output — the
    // stock rlib when the record carries one, the ingot-link binding
    // table for a covered unit. The metadata pair stays the attempt's
    // committed `.rmeta` (the rlib spelling), whatever the artifact is.
    let (artifact, _) = primary_artifact_of(prior, &slice[position], pass.out_dir)
        .expect("the reuse gate vouched an artifact before resolving");
    let harvested: HarvestedUnit = reused_outcome(prior, &artifact, &rmeta, graph_unit, current)
        .expect("the reusable unit keeps its outputs");
    let (outcome, record, metadata) = harvested;
    let rlib = slice[position].rlib_path(pass.out_dir);
    let unit = &mut slice[position];
    unit.reused_set(&record, &outcome, metadata, &rlib);
    unit.fe_run = Some(SchedRun {
        unit: position,
        graph_index: unit.graph_index,
        package: unit.package.clone(),
        name: unit.name.clone(),
        phase: Phase::Fe,
        class: Class::P,
        start_us: now_us,
        commit_us: now_us,
        dispatched: false,
        joint: false,
        speculated: false,
        session_wall_us: None,
    });
    unit.cg_run = Some(SchedRun {
        unit: position,
        graph_index: unit.graph_index,
        package: unit.package.clone(),
        name: unit.name.clone(),
        phase: Phase::Cg,
        class: Class::E,
        start_us: now_us,
        commit_us: now_us,
        dispatched: false,
        joint: false,
        speculated: false,
        session_wall_us: None,
    });
}

impl SliceUnit {
    /// Adopt a reuse resolution: the prior outputs, the fresh read-list,
    /// and the prior metadata pair (what the arena still carries). The
    /// vouched key is the record's primary artifact — the stock rlib, or
    /// the ingot-link binding table for a covered unit (§5 W46).
    fn reused_set(
        &mut self,
        record: &UnitRecord,
        outcome: &UnitOutcome,
        metadata: Option<(PathBuf, Key)>,
        rlib: &Path,
    ) {
        self.metadata = metadata;
        // §5 W46: rlib_key names a real stock rlib a stock CG session
        // binds from disk. A reused covered unit's artifact of record is
        // the ingot link — its key rides the record and the outcome,
        // rlib_key stays None so a stock consumer's gate waits for the
        // demand propagation instead of compiling against a missing rlib,
        // and the unit carries the covered flag the wave-end resolution
        // reads when a later generation turns a consumer stock-bound.
        self.rlib_key = (outcome.rlib == rlib).then_some(outcome.output_key);
        self.covered = Some(outcome.rlib != rlib);
        self.record = Some(record.clone());
        self.outcome = Some(outcome.clone());
        self.stage = Stage::Done;
    }
}

/// The FE attempt's job (§2.4.1): the stock argv with the plugin path
/// riding the wire, `--emit=link,metadata` so the front-end's standalone
/// `.rmeta` lands where the phase boundary reads it. The input is the
/// unit's primary source under its canonical name (W35), and the whole
/// source table rides the job so `mod` resolution reads the CAS. Lib units
/// only: a bin never dispatches an FE (it is CG-only, W37).
///
/// The NO-PLUGIN build's FE session is the unit's WHOLE compile: one
/// session, one rlib, one metadata — harvested at its own outcome (see
/// `process_outcome`'s `(Fe, Ok)` joint arm), with NO CG node at all. The
/// W39 debt rerun proved why the two-session shape cannot stand: the FE-era
/// and CG-era artifacts of one unit carry DIFFERENT SVHs (codegen's symbol
/// CRCs enter the hash), two sessions wrote the same artifact path, and the
/// SVH a dependent embedded depended on which wrote last — rustc's
/// `colliding StableCrateId values` at width ≥ 2, and the cross-checkout
/// byte-identity rows failing on which race each checkout won. One session
/// per joint unit closes it by construction; the plugin build keeps its
/// two-phase split (the attempt falls back, the CG re-invocation is the
/// artifact of record).
/// The W41 disambiguation flags: a collided unit's compile carries
/// `-C metadata` (rustc derives the crate's `StableCrateId` from it — two
/// same-named crates must not collide inside a session's metadata, the
/// exact shape the W38 mid-flight-probe bug pinned at width ≥ 2) and
/// `-C extra-filename` (the emitted `lib<name>-<suffix>.rlib`/`.rmeta`
/// filenames match [`SliceUnit::rlib_path`]). An empty suffix carries no
/// flags — every non-collided unit's argv is byte-identical to the
/// pre-W41 shape.
fn disambiguation_args(suffix: &str) -> Vec<String> {
    if suffix.is_empty() {
        return Vec::new();
    }
    let hash = suffix.trim_start_matches('-');
    vec![
        "-C".to_owned(),
        format!("metadata={hash}"),
        "-C".to_owned(),
        format!("extra-filename={suffix}"),
    ]
}

/// The W48 per-unit `-L dependency=` search dirs (the proc-macro host's
/// dep-closure directory): the consumer's rustc resolves the closure
/// members the propagation bound — and a member's own deps, which ride a
/// search path exactly as the main path's own `-L` rule does. Empty for
/// units whose macros carry no registry dep closure.
fn link_search_args(pass: &BuildPass<'_>, graph_index: usize) -> Vec<String> {
    // W49: the macro dirs ride EVERY compile when the closure carries
    // proc-macros — the `-L` search hint is what rustc's transitive
    // metadata walk resolves through, and a unit that binds no macro
    // itself still loads deps whose rmeta re-exports macro items
    // (`serde_json` loading `serde`'s derive re-export). The per-consumer
    // dirs (W48's fold) ride first, then the closure-wide pair; `-L`
    // dedupes by spelling and keys nothing.
    pass.unit_link_search
        .get(&graph_index)
        .into_iter()
        .flatten()
        .chain(pass.macro_search_dirs.iter())
        .flat_map(|dir| ["-L".to_owned(), format!("dependency={}", dir.display())])
        .collect()
}

/// The script-emitted `--cfg` arguments one unit compiles with (W49): the
/// build-script pass's per-unit list, spelled exactly as cargo would.
fn script_cfg_args(pass: &BuildPass<'_>, graph_index: usize) -> Vec<String> {
    pass.unit_cfgs
        .get(&graph_index)
        .into_iter()
        .flatten()
        .flat_map(|cfg| ["--cfg".to_owned(), cfg.clone()])
        .collect()
}

fn fe_job(pass: &BuildPass<'_>, position: usize) -> Pending {
    let unit = &pass.graph.units()[pass.slice_units[position]];
    let sources = &pass.unit_sources[&pass.slice_units[position]];
    let primary = &pass.unit_primary[&pass.slice_units[position]];
    let disambiguator = pass
        .unit_disambiguators
        .get(&pass.slice_units[position])
        .cloned()
        .unwrap_or_default();
    let rlib = pass
        .out_dir
        .join(format!("lib{}{disambiguator}.rlib", unit.name));
    let rmeta = rmeta_of(&rlib);
    let dep_pairs = dep_pairs_of(pass, position);
    let mut args = rustc_args(unit, primary, &dep_pairs, pass.out_dir, "link,metadata");
    args.push(crate::pool::remap_prefix_arg(&pass.request.root));
    args.extend(link_search_args(pass, pass.slice_units[position]));
    args.extend(disambiguation_args(&disambiguator));
    args.extend(pass.request.flags.iter().cloned());
    args.extend(script_cfg_args(pass, pass.slice_units[position]));
    Pending {
        position,
        phase: NodePhase::Fe,
        job: Job {
            args,
            sources: sources
                .iter()
                .map(|(path, key)| (path.clone(), *key))
                .collect(),
            outputs: vec![rlib.clone(), rmeta.clone()],
            plugin: pass.plugin.as_ref().map(|path| path.display().to_string()),
            env: pass
                .unit_env
                .get(&pass.slice_units[position])
                .cloned()
                .unwrap_or_default(),
            incremental: true,
        },
        rmeta,
        attempts: 0,
    }
}

/// The CG re-invocation's job (§2.4.5): stock rustc — the rlib artifact of
/// record for a lib, the extension-free executable for a bin (W37: the
/// bin's stock link, `--crate-type=bin`, plugin absent — the plugin is the
/// lib forge path, and a bin compiles through the stock path).
///
/// W50 (the CORPUS-50 plugin-path cold build's E0460): the lib
/// re-invocation emits `link,metadata` — its OWN `.rmeta`, one
/// internally-consistent (rlib, rmeta) pair at the CG generation. The
/// attempt's stale `.rmeta` beside the fresh rlib shadowed the matching
/// rlib in every `-L` metadata walk (rustc's locator prefers the
/// standalone `.rmeta`), so a depth-2 transitive resolution read the
/// attempt's generation against the CG's expectation and refused
/// (`found possibly newer version`). The pair re-commits at the CG
/// harvest (`metadata_key`'s address — the attempt's copy stays in the
/// CAS history), so the reuse vouches and the FE gates read the
/// generation the files carry. A bin keeps `--emit=link`: its metadata
/// emit is an empty file nothing gates on.
fn cg_job(pass: &BuildPass<'_>, position: usize) -> Pending {
    let graph_index = pass.slice_units[position];
    let unit = &pass.graph.units()[graph_index];
    let sources = &pass.unit_sources[&graph_index];
    let primary = &pass.unit_primary[&graph_index];
    let disambiguator = pass
        .unit_disambiguators
        .get(&graph_index)
        .cloned()
        .unwrap_or_default();
    let emit = if unit.kind == TargetKind::Bin {
        "link"
    } else {
        "link,metadata"
    };
    let (artifact, outputs) = if unit.kind == TargetKind::Bin {
        let exe = pass.out_dir.join(&unit.name);
        (exe.clone(), vec![exe])
    } else {
        let rlib = pass
            .out_dir
            .join(format!("lib{}{disambiguator}.rlib", unit.name));
        (rlib.clone(), vec![rlib])
    };
    let dep_pairs = dep_pairs_of(pass, position);
    let mut args = rustc_args(unit, primary, &dep_pairs, pass.out_dir, emit);
    args.push(crate::pool::remap_prefix_arg(&pass.request.root));
    args.extend(script_cfg_args(pass, graph_index));
    args.extend(link_search_args(pass, graph_index));
    args.extend(disambiguation_args(&disambiguator));
    args.extend(pass.request.flags.iter().cloned());
    Pending {
        position,
        phase: NodePhase::Cg,
        job: Job {
            args,
            sources: sources
                .iter()
                .map(|(path, key)| (path.clone(), *key))
                .collect(),
            outputs,
            plugin: None,
            env: pass.unit_env.get(&graph_index).cloned().unwrap_or_default(),
            incremental: true,
        },
        rmeta: rmeta_of(&artifact),
        attempts: 0,
    }
}

/// The `--extern` pairs every session binds: the dependency's name and
/// its rlib path. At the FE gate the path holds the metadata container
/// the coordinator materialized from the dependency's committed `.rmeta`
/// ([`materialize_metadata_container`]) — rustc stats the extern path
/// before any metadata loader runs, so the path must exist for the FE
/// attempt to resolve the crate — and the §2.3.4 bridge serves the bytes
/// from the arena at one memcpy. At the CG gate the path holds the real
/// rlib artifact of record, whose CG gate guarantees it landed. Every
/// dependency in the gate set is a lib unit (a bin is a leaf — no unit
/// gates on one).
fn dep_pairs_of(pass: &BuildPass<'_>, position: usize) -> Vec<(String, PathBuf)> {
    let graph_index = pass.slice_units[position];
    let unit = &pass.graph.units()[graph_index];
    let position_of: BTreeMap<usize, usize> = pass
        .slice_units
        .iter()
        .enumerate()
        .map(|(pos, &index)| (index, pos))
        .collect();
    let mut pairs: Vec<(String, PathBuf)> = unit
        .deps
        .iter()
        .filter_map(|dep| position_of.get(dep).map(|&pos| (dep, pos)))
        .map(|(dep, _pos)| {
            let dep_unit = &pass.graph.units()[*dep];
            // W41: the dep's own suffix — a collided dependency's rlib
            // carries it, and the `--extern` binding must name the exact
            // file (the `-L` search would alias the two versions).
            let suffix = pass
                .unit_disambiguators
                .get(dep)
                .cloned()
                .unwrap_or_default();
            let rlib = pass
                .out_dir
                .join(format!("lib{}{suffix}.rlib", dep_unit.name));
            // W49: the extern name is the DECLARED key the consumer's
            // manifest spells for this dependency — a `package = "…"`
            // rename (`memmap = { package = "memmap2" }`) binds the name
            // the code imports, never the dependency's crate name.
            let declared = pass
                .manifests
                .get(unit.package.as_str())
                .and_then(|manifest| {
                    manifest
                        .dependencies
                        .iter()
                        .find(|spec| spec.name == dep_unit.package)
                        // cargo's extern key normalizes the declared
                        // key's dashes to underscores (the identifier the
                        // code binds: `grep-matcher` imports as
                        // `grep_matcher`).
                        .map(|spec| spec.declared_name.replace('-', "_"))
                })
                .unwrap_or_else(|| dep_unit.name.clone());
            (declared, rlib)
        })
        .collect();
    // §3.1 W34: append the proc-macro dylib's path as an extra `--extern`
    // pair — a consumer crate that depends on a `[lib] proc-macro = true`
    // crate binds the host dylib here, so its compile resolves the macro
    // through the CAS-keyed dylib (not a disk lib). The dylib's content key
    // joins the read-list in `assemble_current`.
    if let Some(macro_externs) = pass.unit_externs.get(&graph_index) {
        pairs.extend(macro_externs.iter().cloned());
    }
    pairs
}

/// Place every ready node into the shortest preferred-class deque
/// (§2.3.6): FE only onto P slots; CG onto E slots, or onto P when the
/// class has no dedicated slots. Round-robin cursors keep the placement
/// spread so tail theft has something to find.
fn place_ready(
    ready: &mut VecDeque<usize>,
    phase: NodePhase,
    slots: &mut [Slot],
    cursor: &mut usize,
    job: impl Fn(usize) -> Pending,
) {
    let preferred: Vec<usize> = (0..slots.len())
        .filter(|&slot| match phase {
            NodePhase::Fe => slots[slot].class == Class::P,
            NodePhase::Cg => slots[slot].class == Class::E,
        })
        .collect();
    let fallback: Vec<usize> = (0..slots.len())
        .filter(|&slot| slots[slot].class == Class::P)
        .collect();
    while let Some(position) = ready.pop_front() {
        let pool_of = if preferred.is_empty() {
            &fallback
        } else {
            &preferred
        };
        let mut best = pool_of[*cursor % pool_of.len()];
        *cursor = cursor.wrapping_add(1);
        for &slot in pool_of {
            if slots[slot].parked < slots[best].parked {
                best = slot;
            }
        }
        slots[best].queue.push(job(position));
        slots[best].parked += 1;
    }
}

/// Take the next node for `slot`: its own deque's bottom first, then a
/// tail theft from another slot (§2.3.6: "steal from tail"). An FE node
/// only runs on a P slot — an E slot that stole one hands it to the
/// shortest P deque instead.
fn take_work(slots: &mut [Slot], slot: usize) -> Option<Pending> {
    if let Some(pending) = slots[slot].queue.pop() {
        slots[slot].parked -= 1;
        return Some(pending);
    }
    let count = slots.len();
    for offset in 1..count {
        let other = (slot + offset) % count;
        if let Steal::Success(pending) = slots[other].stealer.steal() {
            slots[other].parked -= 1;
            if pending.phase == NodePhase::Fe && slots[slot].class == Class::E {
                // FE stays on the P side (§2.3.6): re-home the theft.
                let target = (0..count)
                    .filter(|&s| slots[s].class == Class::P)
                    .min_by_key(|&s| slots[s].parked)
                    .expect("a pool always holds a P slot");
                slots[target].queue.push(pending);
                slots[target].parked += 1;
                continue;
            }
            return Some(pending);
        }
    }
    None
}

/// Record a dispatch in the unit's trace runs: the node's window opens.
fn record_dispatch(
    unit: &mut SliceUnit,
    position: usize,
    phase: NodePhase,
    class: Class,
    base: &Instant,
) {
    let now_us = u64::try_from(base.elapsed().as_micros()).unwrap_or(u64::MAX);
    let run = SchedRun {
        unit: position,
        graph_index: unit.graph_index,
        package: unit.package.clone(),
        name: unit.name.clone(),
        phase: phase.trace_phase(),
        class,
        start_us: now_us,
        commit_us: now_us,
        dispatched: true,
        joint: false,
        speculated: false,
        session_wall_us: None,
    };
    match phase {
        NodePhase::Fe => unit.fe_run = Some(run),
        NodePhase::Cg => unit.cg_run = Some(run),
    }
}

/// The freshness vouch the reuse gate runs over a speculation record
/// (§1.4 2c): the session's shape must be the front-end this build would
/// run (profile and flags fold into unit identity, §2.1), every current
/// source key must be among the reads the session's VFS recorded (INV-01:
/// the record explains the inputs it vouches), and every dependency's
/// committed metadata key must be the one the session compiled against —
/// a dependency that rebuilt since the speculation invalidates the
/// speculated front-end the same way it invalidates any stale record.
#[must_use]
pub fn speculation_fresh(
    record: &SpeculationRecord,
    profile: Profile,
    flags: &[String],
    sources: &[Key],
    deps: &[(String, Key)],
) -> bool {
    if record.profile != profile || record.flags != flags {
        return false;
    }
    for source in sources {
        if !record.source_reads.contains(source) {
            return false;
        }
    }
    for (name, key) in deps {
        if !record
            .dep_metadata
            .iter()
            .any(|(record_name, record_key)| record_name == name && record_key == key)
        {
            return false;
        }
    }
    true
}

/// The §1.4 2c warm serve at the reuse gate: probe the package's
/// speculation head, vouch the record the head names against the build's
/// current inputs, and — when the vouch holds — adopt the speculated
/// `.rmeta` as the FE node's committed metadata instead of dispatching a
/// worker. The bytes are read from the record's own output entry and
/// verified by their content key before the arena commit (INV-01: never
/// serve unverified bytes); a vouch that fails, or a head that is simply
/// absent, leaves the unit on the dispatch path.
fn serve_speculated_fe(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    arena: &mut MappedStore,
    slice: &mut [SliceUnit],
    position: usize,
    base: &Instant,
) -> Result<bool, DriverError> {
    let unit = &slice[position];
    let head_key = speculation_head_key(&unit.package);
    let Some((_, head_bytes)) = records.get(&head_key).map_err(DriverError::from)? else {
        return Ok(false);
    };
    let record_key = speculation_head_decode(&head_bytes)
        .map_err(|error| DriverError::Io(format!("the speculation head is unreadable: {error}")))?;
    let Some((_, record_bytes)) = records.get(&record_key).map_err(DriverError::from)? else {
        return Err(DriverError::Io(format!(
            "the speculation head of `{}` names a record that is not committed",
            unit.package
        )));
    };
    let record = SpeculationRecord::decode(&record_bytes).map_err(|error| {
        DriverError::Io(format!("the speculation record is unreadable: {error}"))
    })?;

    // The vouch: the build's current inputs against the record's evidence.
    let sources: Vec<Key> = pass.unit_sources[&unit.graph_index]
        .iter()
        .map(|(_, key)| *key)
        .collect();
    let deps: Vec<(String, Key)> = unit
        .fe_deps
        .iter()
        .filter_map(|&dep| {
            slice[dep]
                .metadata
                .as_ref()
                .map(|(_, key)| (slice[dep].name.clone(), *key))
        })
        .collect();
    if !speculation_fresh(&record, unit.profile, &pass.request.flags, &sources, &deps) {
        return Ok(false);
    }

    // The record's own output entry, read back and vouched by key. The
    // speculated session's standalone `.rmeta` sits at the same canonical
    // path the FE phase boundary reads (the §1.4 2b attempt's out dir is
    // the build's own).
    let rmeta_path = unit.rmeta_path(pass.out_dir);
    let Some((record_path, record_key)) = record
        .outputs
        .iter()
        .find(|(path, _)| path == &rmeta_path)
        .map(|(path, key)| (path.clone(), *key))
    else {
        return Ok(false);
    };
    let Ok(bytes) = fs::read(&record_path) else {
        return Ok(false);
    };
    if bytes.first_chunk::<4>() != Some(&RMETA_MAGIC) || Key::of(&bytes) != record_key {
        // The speculated bytes are gone or no longer what the record
        // vouched: the gate computes its own front-end.
        return Ok(false);
    }
    let rlib = unit.rlib_path(pass.out_dir);
    arena
        .insert(metadata_key(&rlib), Tag::Metadata.pack(false), &bytes)
        .map_err(DriverError::from)?;
    arena.commit().map_err(DriverError::from)?;
    materialize_metadata_container(&rlib, &bytes)?;
    let now_us = u64::try_from(base.elapsed().as_micros()).unwrap_or(u64::MAX);
    let unit = &mut slice[position];
    unit.metadata = Some((rmeta_path, record_key));
    unit.fe_run = Some(SchedRun {
        unit: position,
        graph_index: unit.graph_index,
        package: unit.package.clone(),
        name: unit.name.clone(),
        phase: Phase::Fe,
        class: Class::P,
        start_us: now_us,
        commit_us: now_us,
        dispatched: false,
        joint: false,
        speculated: true,
        session_wall_us: None,
    });
    unit.stage = Stage::FeCommitted;
    Ok(true)
}

/// Commit an in-flight FE's metadata when its `.rmeta` reads stable: same
/// length across a poll tick, the plan's magic verified. The commit is
/// the phase boundary (§2.3.6) and the W08 ingest edge (§2.3.4) — the
/// dependents' sessions are served from this record. Returns whether the
/// boundary closed.
fn try_commit_metadata(
    arena: &mut MappedStore,
    pass: &BuildPass<'_>,
    unit: &mut SliceUnit,
    state: &mut InFlight,
    base: &Instant,
) -> Result<bool, DriverError> {
    let path = state.pending.rmeta_of_job().to_path_buf();
    let Ok(meta) = fs::metadata(&path) else {
        return Ok(false);
    };
    let len = meta.len();
    if state.rmeta_len != Some(len) {
        state.rmeta_len = Some(len);
        return Ok(false);
    }
    let Ok(bytes) = fs::read(&path) else {
        return Ok(false);
    };
    if bytes.len() as u64 != len || bytes.first_chunk::<4>() != Some(&RMETA_MAGIC) {
        return Ok(false);
    }
    // The content half of the stability probe: the bytes must repeat
    // across two polls at the same length before they are the committed
    // metadata (see `rmeta_key`). A first sighting of these bytes is
    // exactly that first sighting — the next poll decides.
    let key = Key::of(&bytes);
    if state.rmeta_key != Some(key) {
        state.rmeta_key = Some(key);
        return Ok(false);
    }
    let rlib = unit.rlib_path(pass.out_dir);
    let started = std::time::Instant::now();
    arena
        .insert(metadata_key(&rlib), Tag::Metadata.pack(false), &bytes)
        .map_err(DriverError::from)?;
    // §2.2.1: the flip commit is "no lock and no sync" — the segment and
    // the head slot land in the shared mapping's page cache, which is
    // every worker's read path (MAP_SHARED coherence), and durability is
    // the build's end checkpoint ([`drive_two_phase`]'s final flush), not
    // a per-front-end msync.
    arena.commit().map_err(DriverError::from)?;
    materialize_metadata_container(&rlib, &bytes)?;
    smelt_cas::stats::add_us(
        smelt_cas::stats::METADATA_COMMIT,
        smelt_cas::stats::elapsed_us(started.elapsed()),
    );
    smelt_cas::stats::add_bytes(smelt_cas::stats::METADATA_COMMIT, bytes.len() as u64);
    smelt_cas::stats::bump(smelt_cas::stats::METADATA_COMMIT);
    unit.metadata = Some((path, key));
    close_fe_run(unit, base);
    Ok(true)
}

/// Materialize the metadata container at the dependency's rlib path: a
/// minimal `ar` archive whose `lib.rmeta` member is the committed attempt
/// bytes — the file that lets a dependent's FE attempt resolve the crate
/// while the real rlib is still in codegen (§2.3.6's edge rule gates the
/// dependent on this boundary).
///
/// The container is load-bearing for the extern resolution's two halves:
/// rustc stats the `--extern` path and sniffs its magic *before* any
/// metadata loader runs — a raw `.rmeta` is read straight from disk and
/// the §2.3.4 bridge never engages — while an archive hands the lookup to
/// the loader, whose bridge probe serves the arena's committed bytes (the
/// one-memcpy path, journaled for `smelt why`). The bytes are exactly the
/// committed record's, so a stock session without the plugin decodes the
/// same metadata from the same container; the CG re-invocation replaces
/// the file with the real rlib artifact of record when it lands.
///
/// The W09 fold-transient root cause (the "spurious same-layer reds" the
/// §4.1 warm-edit row refused to record): the front-end emits `link` and
/// `metadata` together, so the real rlib lands at this path around the
/// mid-flight commit — overwriting it with the container would lose the
/// artifact of record and leave the reuse gate comparing the container's
/// bytes, a dependency whose inputs never moved would rebuild, and at
/// corpus scale a whole same-layer fan would redden. The container is
/// therefore created EXCLUSIVELY: a path that already holds bytes is never
/// the container's business, whatever those bytes are — a landed real rlib,
/// or the partial archive of rustc's write still in flight (the guard that
/// classified archives by their members read exactly that partial window
/// as container-shaped, and the truncating rewrite then landed after the
/// session's own link: the cold bin-slice bench's link lost
/// `corelib::value` to a dependency whose rlib path ended up holding the
/// container). `create_new` makes every race with the session's own link
/// resolve the same way: the FE's rlib write truncates over the container
/// and wins (a real rlib is strictly better than the container), or the
/// container is not written at all and the session's own link supplies
/// the artifact. The §2.3.4 bridge serves the committed bytes from the
/// arena either way — the container's own bytes are never the decode
/// source.
fn materialize_metadata_container(rlib: &Path, rmeta: &[u8]) -> Result<(), DriverError> {
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(rlib)
    {
        Ok(mut file) => std::io::Write::write_all(&mut file, &metadata_container_bytes(rmeta))
            .map_err(|error| {
                io_error(
                    &format!("the metadata container at {}", rlib.display()),
                    &error,
                )
            }),
        // The path holds bytes already: the front-end's own rlib landed
        // before this commit (or is landing right now). Leave it — the
        // dependent resolves from the arena's committed record either way.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(io_error(
            &format!("the metadata container at {}", rlib.display()),
            &error,
        )),
    }
}

/// The metadata container bytes: the 8-byte `!<arch>\n` magic, one 60-byte
/// member header naming `lib.rmeta`, and the committed metadata. Fixed
/// timestamps and ids keep the container byte-stable for a given record, so
/// two mid-flight commits of the same record write identical bytes (the
/// idempotence the [`materialize_metadata_container`] skip relies on).
fn metadata_container_bytes(rmeta: &[u8]) -> Vec<u8> {
    // The 60-byte ar member header: name[16] mtime[12] uid[6] gid[6]
    // mode[8] size[10] magic[2].
    let mut container = Vec::with_capacity(8 + 60 + rmeta.len() + rmeta.len() % 2);
    container.extend_from_slice(b"!<arch>\n");
    let mut header = vec![b' '; 60];
    header[..9].copy_from_slice(b"lib.rmeta");
    header[16..28].copy_from_slice(b"0".repeat(12).as_slice());
    header[28..34].fill(b'0');
    header[34..40].fill(b'0');
    header[40..48].copy_from_slice(b"644     ");
    let size_field = rmeta.len().to_string();
    header[48..48 + size_field.len()].copy_from_slice(size_field.as_bytes());
    header[58..60].copy_from_slice(b"`\n");
    container.extend_from_slice(&header);
    container.extend_from_slice(rmeta);
    if rmeta.len() % 2 == 1 {
        container.push(b'\n');
    }
    container
}

/// Close the FE run's window at the metadata commit.
fn close_fe_run(unit: &mut SliceUnit, base: &Instant) {
    let now_us = u64::try_from(base.elapsed().as_micros()).unwrap_or(u64::MAX);
    if let Some(run) = &mut unit.fe_run {
        run.commit_us = now_us;
    }
    unit.stage = Stage::FeCommitted;
}

/// Requeue a node whose worker died mid-run (§2.3.2: the unit is
/// rescheduled on another worker; the partial output was never visible).
/// A third crash fails the build, like a compile error.
fn requeue_node(
    pending: &Pending,
    state: &mut RunState,
    slice: &mut [SliceUnit],
) -> Result<(), DriverError> {
    if pending.attempts >= NODE_ATTEMPTS {
        return Err(DriverError::Worker(format!(
            "the node for `{}::{}` crashed {} times; the pool rescheduled it each time \
             (§2.3.2)",
            slice[pending.position].package, slice[pending.position].name, pending.attempts
        )));
    }
    let position = pending.position;
    match pending.phase {
        NodePhase::Fe => {
            slice[position].fe_queued = true;
            state.ready_fe.push_back(position);
        }
        NodePhase::Cg => {
            slice[position].cg_queued = true;
            state.ready_cg.push_back(position);
        }
    }
    Ok(())
}

/// Handle one delivered outcome (§2.3.2, §2.4.5). The FE window's grant
/// releases whichever way the attempt ends; a crashed worker's node
/// requeues for another slot until its attempts run out.
/// Commit the attempt's metadata at the outcome boundary and record the
/// harvest-boundary commit's latency (W39's S3 instrumentation): the FE
/// session's tail end delivered the attempt before the mid-flight probe
/// saw the bytes stable twice. Used by the recorded fallback's mandate
/// (§2.4.5) and the joint session's defer-to-CG tail.
fn commit_fe_at_outcome(
    arena: &mut MappedStore,
    pass: &BuildPass<'_>,
    slice: &mut [SliceUnit],
    position: usize,
    state: &mut RunState,
) -> Result<(), DriverError> {
    let rmeta = slice[position].rmeta_path(pass.out_dir);
    commit_attempt_metadata(arena, pass, &mut slice[position], &state.base)?;
    record_poll_commit(
        &mut state.trace,
        slice,
        position,
        &rmeta,
        PollBoundary::Harvest,
    );
    Ok(())
}

/// The record/arena pair the FE-Ok harvest touches: the records ledger the
/// harvest writes and the arena the metadata commit serves. Grouped so
/// [`finish_fe_ok`] stays under the `too_many_arguments` threshold without
/// an inline allow (the allow-scan gate forbids those).
struct FeHarvest<'a> {
    records: &'a mut FileStore,
    arena: &'a mut MappedStore,
}

/// The `(Fe, Ok)` arm of [`process_outcome`] — the session answered the
/// whole FE attempt. The plugin produced the whole unit: FE and CG close
/// on this one session (a future Forge's success path, §2.4.4). The CG run
/// is joint — one process drove both halves, so the audit's FE-then-CG
/// edge is exempt, as in the no-plugin mode.
///
/// The W09 fold-transient root cause (the "spurious same-layer reds"):
/// when `try_commit_metadata` already advanced this unit to `FeCommitted`
/// and queued the CG, harvesting here too would record the FE's
/// `--emit=link,metadata` rlib key, then the CG's `--emit=link`
/// re-emission (non-deterministic under `-Cincremental`) would overwrite
/// it — a dependent that read the FE's key between the two harvests then
/// mismatches the recorded one and rebuilds though its inputs never moved.
/// When the CG is queued, the CG harvest is the artifact of record; close
/// the FE window here and let the CG harvest stand, so a unit's recorded
/// rlib key is the one its dependents read.
///
/// The JOINT build's harvest (§5 W39's fixes): the one session's own
/// outputs (rlib + rmeta — one artifact pair, one SVH) are the unit's
/// record, and no CG node exists to overwrite them. The session read its
/// dependencies' rlibs from disk (the joint FE gate waited for them), so
/// its read-list is the complete record the reuse gate vouches (§3.6
/// invariant 1). The plugin-success session (the forge's whole-unit emit,
/// §2.4.4) keeps its own CG-gated harvest below — its dependencies' rlibs
/// may still be in flight. Extracted from [`process_outcome`] so the
/// coordinator stays under the `too_many_lines` threshold (the allow-scan
/// gate forbids inline allows).
///
/// # Errors
///
/// Propagates the metadata-commit and harvest ledger failures.
fn finish_fe_ok(
    pass: &BuildPass<'_>,
    harvest: &mut FeHarvest<'_>,
    slice: &mut [SliceUnit],
    position: usize,
    in_flight: &InFlight,
    state: &mut RunState,
    report: &Report,
) -> Result<(), DriverError> {
    if pass.plugin.is_none() {
        let rmeta = slice[position].rmeta_path(pass.out_dir);
        if !in_flight.fe_committed {
            commit_attempt_metadata(harvest.arena, pass, &mut slice[position], &state.base)?;
        }
        record_poll_commit(
            &mut state.trace,
            slice,
            position,
            &rmeta,
            PollBoundary::Harvest,
        );
        let (outcome, record, rlib_key) = harvest_unit(
            pass,
            harvest.records,
            harvest.arena,
            slice,
            position,
            &HarvestInputs {
                reads: &report.reads,
                outputs: &report.outputs,
                base: &state.base,
            },
        )?;
        let now_us = u64::try_from(state.base.elapsed().as_micros()).unwrap_or(u64::MAX);
        let unit = &mut slice[position];
        unit.cg_run = Some(SchedRun {
            unit: position,
            graph_index: unit.graph_index,
            package: unit.package.clone(),
            name: unit.name.clone(),
            phase: Phase::Cg,
            class: unit.fe_run.as_ref().map_or(Class::P, |run| run.class),
            start_us: unit.fe_run.as_ref().map_or(now_us, |run| run.start_us),
            commit_us: now_us,
            dispatched: true,
            joint: true,
            speculated: false,
            // One session drove both halves (§2.4.4): the CG run carries
            // the same wall the FE run's dedicated row reports — the
            // joint session's own `compiler_entrypoint` wall.
            session_wall_us: unit.fe_run.as_ref().and_then(|run| run.session_wall_us),
        });
        unit.record = Some(record);
        unit.outcome = Some(outcome);
        unit.rlib_key = Some(rlib_key);
        unit.stage = Stage::Done;
        return Ok(());
    }
    if in_flight.fe_committed {
        return Ok(());
    }
    commit_fe_at_outcome(harvest.arena, pass, slice, position, state)?;
    // The R1 ruling's joint-harvest guard: the FE gate is the
    // metadata edge alone (§2.3.6), so a plugin-success session
    // can complete while its dependencies' rlibs are still in
    // codegen — a harvest NOW would record a `deps` read-list the
    // next generation can never explain (§3.6 invariant 1: a key
    // missing an input is a bug). The stage is FeCommitted (the
    // metadata boundary closed above), so the CG gate takes over:
    // when the dependencies' rlibs land, the CG re-invocation
    // completes the unit with the full read-list — the same
    // re-invocation flow a recorded fallback drives.
    let cg_open = slice[position]
        .cg_deps
        .iter()
        .all(|&dep| slice[dep].rlib_key.is_some());
    if !cg_open {
        return Ok(());
    }
    let (outcome, record, rlib_key) = harvest_unit(
        pass,
        harvest.records,
        harvest.arena,
        slice,
        position,
        &HarvestInputs {
            reads: &report.reads,
            outputs: &report.outputs,
            base: &state.base,
        },
    )?;
    let now_us = u64::try_from(state.base.elapsed().as_micros()).unwrap_or(u64::MAX);
    let unit = &mut slice[position];
    unit.cg_run = Some(SchedRun {
        unit: position,
        graph_index: unit.graph_index,
        package: unit.package.clone(),
        name: unit.name.clone(),
        phase: Phase::Cg,
        class: unit.fe_run.as_ref().map_or(Class::P, |run| run.class),
        start_us: unit.fe_run.as_ref().map_or(now_us, |run| run.start_us),
        commit_us: now_us,
        dispatched: true,
        joint: true,
        speculated: false,
        // One session drove both halves (§2.4.4): the CG run carries the
        // same wall the FE run's dedicated row reports — the joint
        // session's own `compiler_entrypoint` wall, not a second session.
        session_wall_us: unit.fe_run.as_ref().and_then(|run| run.session_wall_us),
    });
    unit.record = Some(record);
    unit.outcome = Some(outcome);
    unit.rlib_key = Some(rlib_key);
    unit.stage = Stage::Done;
    Ok(())
}

fn process_outcome(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    arena: &mut MappedStore,
    slice: &mut [SliceUnit],
    pool: &mut Pool,
    state: &mut RunState,
    delivered: Delivered,
) -> Result<(), DriverError> {
    let Delivered {
        slot,
        mut in_flight,
        outcome,
    } = delivered;
    let position = in_flight.pending.position;
    let phase = in_flight.pending.phase;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(_error) => {
            // A closed pipe: the worker crashed mid-node (§2.3.2). The slot
            // is retired; the node requeues for another worker — until it
            // has spent its attempts, which fails the build like a compile
            // error. The crash itself is reported through the requeue's
            // attempt budget, not this diagnostic.
            pool.retire(slot);
            in_flight.grant = None;
            requeue_node(&in_flight.pending, state, slice)?;
            return Ok(());
        }
    };
    // The FE window's grant ends with the outcome: the metadata committed
    // (mid-flight) or the attempt closed either way (§2.1).
    in_flight.grant = None;
    // The session's own phase timings (§5 W45's per-cycle breakdown): the
    // worker-side rows — `vfs_materialize` (the session's RAM arena out of
    // the shared mapping) and `session_wall` (the `compiler_entrypoint`
    // call) — aggregate per phase into the build answer, and the build
    // report's phase list carries them beside the coordinator's own rows.
    // The node's own row (the dedicated measurement row, the W47 gate's
    // FE-window split): the session wall lands on THIS node's run record,
    // keyed to the unit the session drove — a detector comparing session
    // work reads the row, not the dispatch→commit window, whose pool
    // pickup / pipe / respawn terms ride no session's work (§2.3.2). The
    // fallback frame carries the session's timings too (proto v5): a
    // recorded fallback's attempt did the work (the incremental load, the
    // typeck, the boundary save) and its wall is evidence like an Ok
    // session's — exactly where the covered path rides a fallback every
    // cycle.
    let session_rows: Option<&[(String, u64)]> = match &outcome {
        Outcome::Ok(report) => Some(&report.timings),
        Outcome::Fallback(_, timings) => Some(timings),
        Outcome::Err(_) => None,
    };
    if let Some(rows) = session_rows {
        for (name, us) in rows {
            let slot = state.worker_timings.entry(name.clone()).or_insert((0, 0));
            slot.0 += *us;
            slot.1 += 1;
        }
        let run = match phase {
            NodePhase::Fe => slice[position].fe_run.as_mut(),
            NodePhase::Cg => slice[position].cg_run.as_mut(),
        };
        let wall = rows
            .iter()
            .find(|(name, _)| name == "session_wall")
            .map(|(_, us)| *us);
        if let Some(run) = run {
            run.session_wall_us = wall;
        }
    }
    match (phase, outcome) {
        (NodePhase::Fe, Outcome::Fallback(_reason, _timings)) => {
            // §2.4.5: the recorded reason is the re-invocation's mandate.
            // The worker exits after reporting; retire the slot so the CG
            // lands on a fresh process.
            pool.retire(slot);
            if !in_flight.fe_committed {
                commit_fe_at_outcome(arena, pass, slice, position, state)?;
            }
            // §5 W46: the attempt's coverage telemetry vouches now — the
            // covered-emit record, the identity derivation, and the index
            // are all committed by the time the outcome lands. The covered
            // unit parks (the FeCommitted arm refuses to queue its CG);
            // the wave-end resolution closes it on the linked ingots or
            // queues the stock fallback its consumers demand.
            let crate_name = slice[position].name.clone();
            slice[position].covered = Some(covered_vouch(pass, &crate_name, &mut state.evidence)?);
            // The FE boundary is closed (mid-flight or here); the CG gate
            // opens on the next advance pass.
            Ok(())
        }
        (NodePhase::Fe, Outcome::Ok(report)) => finish_fe_ok(
            pass,
            &mut FeHarvest { records, arena },
            slice,
            position,
            &in_flight,
            state,
            &report,
        ),
        (NodePhase::Cg, Outcome::Ok(report)) => {
            commit_cg_rmeta_pair(pass, &mut slice[position])?;
            let (outcome, record, rlib_key) = harvest_unit(
                pass,
                records,
                arena,
                slice,
                position,
                &HarvestInputs {
                    reads: &report.reads,
                    outputs: &report.outputs,
                    base: &state.base,
                },
            )?;
            let unit = &mut slice[position];
            unit.record = Some(record);
            unit.outcome = Some(outcome);
            unit.rlib_key = Some(rlib_key);
            unit.stage = Stage::Done;
            Ok(())
        }
        (_, Outcome::Err(message)) => {
            pool.retire(slot);
            // The refusal names the unit (the error-context convention):
            // a compile failure answers "which unit failed", and the
            // worker's own diagnostic rides the message.
            let unit = &slice[position];
            Err(DriverError::Worker(format!(
                "the {}::{} unit failed to compile: {message}",
                unit.package, unit.name
            )))
        }
        (NodePhase::Cg, Outcome::Fallback(reason, _timings)) => Err(DriverError::Worker(format!(
            "a CG session reported a fallback without a plugin attempt: {reason}"
        ))),
    }
}

/// The W50 CG re-invocation's `.rmeta` pair verify: the lib re-invocation
/// emitted its own `.rmeta` (`--emit=link,metadata`) — verify the magic
/// and key it, so the record's metadata key carries the settled pair's
/// content (the attempt's copy stays in the CAS history; the container's
/// mid-flight window is over — the real rlib landed). Bins keep their CG
/// stock artifact as the rlib alone — the bin unit owns no `.rmeta` pair.
///
/// The ARENA re-commit is deliberately NOT here: mid-build the §2.3.6
/// overlap serves consumers from the FE attempt's generation through the
/// live metadata address, and a settled copy written mid-build would mix
/// generations across the metadata chain (a consumer's attempt reading a
/// settled dep beside an intermediate crate's attempt generation fails
/// E0460). The settled pair re-points the addresses at the cycle's end —
/// `BuildSession::build`'s settle commit, after the last session closed.
fn commit_cg_rmeta_pair(pass: &BuildPass<'_>, unit: &mut SliceUnit) -> Result<(), DriverError> {
    if unit.kind == TargetKind::Bin {
        return Ok(());
    }
    let path = unit.rmeta_path(pass.out_dir);
    let bytes = fs::read(&path).map_err(|error| {
        io_error(
            &format!(
                "the CG re-invocation's .rmeta at {} could not be read",
                path.display()
            ),
            &error,
        )
    })?;
    if bytes.first_chunk::<4>() != Some(&RMETA_MAGIC) {
        return Err(DriverError::Io(
            "the CG re-invocation's .rmeta is not a metadata file".to_owned(),
        ));
    }
    let key = Key::of(&bytes);
    unit.metadata = Some((path, key));
    Ok(())
}

/// The attempt's metadata commit at outcome time: the session is over, so
/// the `.rmeta` on disk is complete; verify the magic and commit under the
/// §2.3.4 address (§2.3.4, W08).
fn commit_attempt_metadata(
    arena: &mut MappedStore,
    pass: &BuildPass<'_>,
    unit: &mut SliceUnit,
    base: &Instant,
) -> Result<(), DriverError> {
    let started = std::time::Instant::now();
    let path = unit.rmeta_path(pass.out_dir);
    let bytes = fs::read(&path).map_err(|error| {
        io_error(
            &format!(
                "the attempt's .rmeta at {} could not be read",
                path.display()
            ),
            &error,
        )
    })?;
    if bytes.first_chunk::<4>() != Some(&RMETA_MAGIC) {
        return Err(DriverError::Io(
            "the attempt's .rmeta is not a metadata file".to_owned(),
        ));
    }
    let key = Key::of(&bytes);
    let rlib = unit.rlib_path(pass.out_dir);
    arena
        .insert(metadata_key(&rlib), Tag::Metadata.pack(false), &bytes)
        .map_err(DriverError::from)?;
    // The flip publishes through the shared mapping; the durability
    // checkpoint is the build's end flush (§2.2.1: "no lock and no sync").
    arena.commit().map_err(DriverError::from)?;
    materialize_metadata_container(&rlib, &bytes)?;
    smelt_cas::stats::add_us(
        smelt_cas::stats::METADATA_COMMIT,
        smelt_cas::stats::elapsed_us(started.elapsed()),
    );
    smelt_cas::stats::add_bytes(smelt_cas::stats::METADATA_COMMIT, bytes.len() as u64);
    smelt_cas::stats::bump(smelt_cas::stats::METADATA_COMMIT);
    unit.metadata = Some((path, key));
    close_fe_run(unit, base);
    Ok(())
}

/// The unit's record and answer after its outputs landed: the rlib's bytes
/// are keyed and stored (§1.4 build step 5), the record's read-list is the
/// full current set plus the session's served reads (§3.6 invariant 1:
/// a value is valid by its key *or* its read-list — the worker's VFS
/// journal is the honest half of that), and the CG run's window closes.
/// The serve journal's answer for one dependency address (the §2.3.4
/// evidence store, `SMELT_FALLBACKS` beside the arena): the key the
/// backend last served for the path, or `None` when the store carries no
/// entry (or not a 32-byte key frame — never invent one).
fn served_generation_of(evidence: &FileStore, rlib_path: &Path) -> Option<Key> {
    let (_, bytes) = evidence
        .get(&metadata_serve_key(rlib_path))
        .ok()
        .flatten()?;
    let raw: [u8; 32] = bytes.as_slice().try_into().ok()?;
    Some(Key::from_bytes(raw))
}

/// Whether `served` names a superseded mid-flight generation of a settled
/// dep's metadata (the W50 settle): the serve journal pins `served` to
/// the dep's address, and the store's current bytes at that address agree
/// with the slice's settled key — a NEWER pair replaced the generation
/// the consumer's FE attempt read mid-window. A store/slice disagreement
/// keeps the read (never drop on a mismatched store), and a served key
/// the journal does not pin to any settled dep keeps its read.
fn superseded_by_settlement(
    pass: &BuildPass<'_>,
    arena: &MappedStore,
    slice: &[SliceUnit],
    position: usize,
    served: &Key,
    evidence: &FileStore,
) -> bool {
    let unit = &slice[position];
    for &dep in &unit.cg_deps {
        let Some((_, settled_key)) = &slice[dep].metadata else {
            continue;
        };
        let rlib = slice[dep].rlib_path(pass.out_dir);
        let Some((_, bytes)) = arena.get(&metadata_key(&rlib)).ok().flatten() else {
            continue;
        };
        if Key::of(&bytes) != *settled_key {
            return false;
        }
        if served_generation_of(evidence, &rlib).as_ref() == Some(served) {
            return true;
        }
    }
    false
}

/// The outcome-report inputs a CG harvest folds: the serve journal's
/// reads, the worker's reported outputs, and the cycle's base instant —
/// one struct so the harvest's signature stays under its argument
/// budget (the pedantic gate).
struct HarvestInputs<'a> {
    reads: &'a ReadList,
    outputs: &'a [PathBuf],
    base: &'a Instant,
}

fn harvest_unit(
    pass: &BuildPass<'_>,
    records: &mut FileStore,
    arena: &MappedStore,
    slice: &mut [SliceUnit],
    position: usize,
    inputs: &HarvestInputs<'_>,
) -> Result<(UnitOutcome, UnitRecord, Key), DriverError> {
    // W37: a bin's record keeps the executable alone — it has no committed
    // `.rmeta` pair (the unit never ran an FE; nothing gates on a bin's
    // metadata).
    let (artifact_path, metadata_pair) = {
        let unit = &slice[position];
        if unit.kind == TargetKind::Bin {
            (unit.rlib_path(pass.out_dir), None)
        } else {
            (
                unit.rlib_path(pass.out_dir),
                Some(
                    unit.metadata
                        .clone()
                        .expect("the FE committed before the CG harvested"),
                ),
            )
        }
    };
    let output_path = inputs
        .outputs
        .iter()
        .find(|path| path.as_path() == artifact_path.as_path())
        .cloned()
        .ok_or_else(|| DriverError::Worker("a worker reported no outputs".to_owned()))?;
    let bytes = fs::read(&output_path)
        .map_err(|error| io_error(&format!("reading {}", output_path.display()), &error))?;
    let output_key = Key::of(&bytes);
    let output_tag = if slice[position].kind == TargetKind::Bin {
        Tag::Binary
    } else {
        Tag::Rlib
    };
    records
        .insert(output_key, output_tag.pack(false), &bytes)
        .map_err(DriverError::from)?;
    let mut current = assemble_current(pass, slice, position);
    // W50 settlement: the record describes the FINAL artifact's compile.
    // The §2.3.6 edge rule overlaps a dependency's CG settle with the
    // consumer's FE attempt, so a serve mid-window reads the dependency's
    // ATTEMPT generation (the mid-flight container) — the stock
    // re-invocation that produced this artifact consumed the SETTLED
    // pair instead. A served `Deps` key the serve journal pins to a
    // settled dep's address is that superseded generation: the record
    // rides the stable current side (the W43-correctness precedent),
    // never the mid-flight copy — a mid-flight key in the record would
    // re-explain the unit red on every warm cycle (INV-04). Served keys
    // the journal does not pin to a settled dep (the W48 transitive
    // metadata walks) keep their reads.
    for group in Group::ALL {
        if group != Group::Deps {
            current.push_all(group, inputs.reads.group(group));
        }
    }
    for key in inputs.reads.group(Group::Deps) {
        if current.group(Group::Deps).contains(key) {
            current.push(Group::Deps, *key);
            continue;
        }
        let superseded = FileStore::open(pass.evidence_path).is_ok_and(|evidence| {
            superseded_by_settlement(pass, arena, slice, position, key, &evidence)
        });
        if !superseded {
            current.push(Group::Deps, *key);
        }
    }
    let now_us = u64::try_from(inputs.base.elapsed().as_micros()).unwrap_or(u64::MAX);
    let unit = &mut slice[position];
    if let Some(run) = &mut unit.cg_run {
        run.commit_us = now_us;
    }
    let profile = unit.profile;
    let kind = unit.kind;
    let (package, name, unit_key) = (unit.package.clone(), unit.name.clone(), unit.unit_key);
    Ok((
        UnitOutcome {
            package: package.clone(),
            name: name.clone(),
            profile,
            kind,
            rlib: output_path.clone(),
            output_key,
            rebuilt: true,
        },
        UnitRecord {
            package,
            name,
            unit_key,
            read_list: current,
            outputs: match metadata_pair {
                Some((rmeta, metadata_key_of_bytes)) => {
                    vec![(output_path, output_key), (rmeta, metadata_key_of_bytes)]
                }
                None => vec![(output_path, output_key)],
            },
        },
        output_key,
    ))
}

/// The container's exclusivity, at the exact bug surface (the cold
/// bin-slice bench's link lost `corelib::value` to the truncating
/// rewrite): a path that already holds bytes — a landed real rlib, or the
/// partial archive of rustc's write still in flight — is never
/// overwritten by the mid-flight commit.
#[cfg(test)]
mod container_guard_tests {
    use super::*;

    /// A scratch path this test alone owns (pid + nanos).
    fn scratch_rlib(name: &str) -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "smelt-m9-container-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the scratch dir creates");
        dir.join("libdep.rlib")
    }

    #[test]
    fn the_container_never_writes_over_an_existing_file() {
        let rlib = scratch_rlib("held");
        // The partial-write shape the mid-flight window serves: the FE
        // session holds the file open, the archive magic is on disk, the
        // members are not yet flushed. The old guard read exactly this as
        // container-shaped and rewrote it after the session's link.
        let existing: &[u8] = b"!<arch>\n";
        fs::write(&rlib, existing).expect("the rlib path pre-holds bytes");
        let committed: &[u8] = b"rust\0\0\0the committed attempt metadata";
        materialize_metadata_container(&rlib, committed).expect("the materialize answers");
        let after = fs::read(&rlib).expect("the rlib reads");
        assert_eq!(
            after, existing,
            "the container never overwrites the session's own bytes"
        );
        let _ = fs::remove_dir_all(rlib.parent().expect("the scratch dir"));
    }

    #[test]
    fn an_absent_path_still_receives_the_container() {
        let rlib = scratch_rlib("absent");
        let committed: &[u8] = b"rust\0\0\0the committed attempt metadata";
        materialize_metadata_container(&rlib, committed).expect("the materialize answers");
        let after = fs::read(&rlib).expect("the container reads");
        assert!(
            after.starts_with(b"!<arch>\n"),
            "the container is an archive the extern stat+sniff resolves"
        );
        let header = &after["!<arch>\n".len().."!<arch>\n".len() + 60];
        assert!(
            header.starts_with(b"lib.rmeta"),
            "the container's single member is the metadata"
        );
        // The member payload is the committed attempt bytes plus the ar
        // even-size pad (this fixture's length is odd, so one `\n`).
        let mut payload = committed.to_vec();
        if payload.len() % 2 == 1 {
            payload.push(b'\n');
        }
        assert_eq!(
            &after[8 + 60..],
            payload.as_slice(),
            "the member payload is the committed attempt bytes"
        );
        let _ = fs::remove_dir_all(rlib.parent().expect("the scratch dir"));
    }
}
