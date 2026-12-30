//! The `smelt run` command: §1.4's run lifecycle — cold path + hot-reload
//! loop (§5 W20).
//!
//! > "**W20 · `smelt run`: cold + hot-reload loop · L · deps: W17, W18.**
//! >  Deliverables: `smelt run` cold path (load image, exec); watch→driver→
//! >  codegen→image hot-patch loop; running child sees new code without
//! >  restart.
//! >  Acceptance: `cargo run -p xtask -- gate g3` — `run` output == `build`
//! >  output on CORPUS-2 fixture; edit a function body while running ⇒ new
//! >  behavior observed in the child within the patch budget.
//! >  Control: publish without GOT release store ⇒ child must not see
//! >  half-patched code (DST)."
//!
//! The cold path drives the very same §1.4 build lifecycle the `build`
//! command drives (the real worker pool, the real plugin session — the
//! run needs the forge emit's ingots, so the coordinator locates its own
//! driver binary and plugin dylib beside the workspace it was built
//! from), links the emitted records through the real CAS→image edge into
//! the §2.5.1 dev reservation, and executes every bound body through its
//! §2.5.4 GOT entry. The loop re-runs that lifecycle per watcher delta:
//! the real inotify watcher (§2.1's Linux seam; the non-Linux backend is
//! the honest history-lost state) reports the save, the driver re-runs
//! the edited units, the image re-links the replaced derivation through
//! the reload edge — new symbols link, changed compile keys hot-patch
//! through their stable symbol's GOT entry, and callers of moved callees
//! re-publish against the new slots — and the child (the [`EntryHandle`]s
//! created once at start, never re-created) re-observes through the same
//! entries it already holds. No restart. A history-lost watcher serves no
//! events, so the loop's full stat sweep owns the delta instead (§2.1's
//! git racy-clean rule, W29's "history-lost full-sweep rule"): every idle
//! poll re-derives the save set from the filesystem and resumes.
//!
//! W37 splits the COLD path on the workspace's shape: a workspace whose
//! build scheduled bin units executes the real binaries — one spawned
//! child process per bin, its stdout and exit status observed and reported
//! ([`execute_bins_cold`]) — while an image workspace keeps the §1.4
//! lifecycle above in full. The named boundary holds: bin hot-patch is not
//! faked; the dev-image body-GOT executor remains the lib hot-patch path.
//!
//! The module also carries the loop's sans-IO decision core
//! ([`audit_reload`]): the §1.4 cycle's step order, audited over the real
//! cycle's own record, with the planted control for the plan's DST
//! clause — a relink whose publish never happens ([`planted_skip_publish`])
//! must be caught, because a child that observes after an unpublished
//! relink is exactly the half-patched exposure the plan forbids.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use smelt_cas::{Binding, EntryHandle, FileStore, Image, Isa, SweepFile, Watcher, drive_sweep};
use smelt_engine::{BuildReport, BuildRequest, DriverError, UnitOutcome, run_build};
use smelt_image::{
    LinkError, LinkedKeys, ReloadOutcome, bind_stock_panic, dev_image_for, link_crate_ingots,
    register_crate_unwind, reload_crate_ingots_outcome,
};

/// The extra rustc flag the run lifecycle compiles with — the W12/W16
/// acceptance's own flag: the D-04 v1 subset's arithmetic is the Forge
/// core's unchecked word ops, so overflow-checked MIR would record a
/// fallback reason and the fixture would emit no ingots to run.
pub(crate) const FORGE_FLAG: &str = "-Cdebug-assertions=no";

/// One step of the §1.4 hot-reload cycle, in plan order: the watcher
/// reports the save, the driver re-runs the edited units, the image
/// re-links the replaced derivation, the §2.5.4 publish lands, the child
/// re-observes through its entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadStep {
    /// The watcher delivered the save delta (§2.1).
    WatchDelta,
    /// The driver re-ran the units the delta reached (§1.4 steps 1–4).
    Rebuild,
    /// The image re-linked the replaced ingot derivation (§2.5.6).
    Relink,
    /// Every mutation ended in the §2.5.4 publish (write → icache clean →
    /// sync-core membarrier → one release store), verified against the
    /// image's publish journal.
    Publish,
    /// The child re-loaded through its GOT entries and re-observed.
    Observe,
}

/// The plan's cycle order — the honest schedule [`audit_reload`] holds.
///
/// # Panics
///
/// Never: the schedule is a constant.
#[must_use]
pub fn reload_schedule() -> Vec<ReloadStep> {
    vec![
        ReloadStep::WatchDelta,
        ReloadStep::Rebuild,
        ReloadStep::Relink,
        ReloadStep::Publish,
        ReloadStep::Observe,
    ]
}

/// The cycle audit's findings: what a recorded cycle did out of order or
/// left undone. `Clean` means the cycle walked the §1.4 order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadAudit {
    violations: Vec<String>,
}

impl ReloadAudit {
    /// Whether the recorded cycle is the plan's.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty()
    }

    /// The findings, one line each.
    #[must_use]
    pub fn violations(&self) -> &[String] {
        &self.violations
    }
}

/// Audit a recorded cycle against the §1.4 order: the steps must walk the
/// schedule in order, a relink must be published before the child
/// observes (INV-09 at the loop level — the half-patched exposure the
/// plan's control names), and the child must observe.
#[must_use]
pub fn audit_reload(steps: &[ReloadStep]) -> ReloadAudit {
    let schedule = reload_schedule();
    let mut violations = Vec::new();
    if steps.is_empty() {
        violations.push("the cycle recorded no steps".to_owned());
        return ReloadAudit { violations };
    }
    let mut cursor = 0_usize;
    for step in steps {
        match schedule.iter().position(|planned| planned == step) {
            Some(position) if position >= cursor => cursor = position,
            Some(position) => violations.push(format!(
                "step {step:?} walks backwards in the §1.4 order (position \
                 {position} behind cursor {cursor})"
            )),
            None => violations.push(format!("step {step:?} is not a §1.4 cycle step")),
        }
    }
    let relinked = steps.contains(&ReloadStep::Relink);
    let published = steps.contains(&ReloadStep::Publish);
    let observed = steps.contains(&ReloadStep::Observe);
    if relinked && !published {
        violations.push(
            "the cycle relinked without publishing: a child observing after \
             an unpublished relink reads half-patched code (INV-09)"
                .to_owned(),
        );
    }
    if !observed {
        violations.push("the cycle never observed: the child holds no answer".to_owned());
    }
    ReloadAudit { violations }
}

/// The §5 W20 control's planted mutation: a cycle that relinks the
/// replaced derivation and observes — with the publish step skipped. The
/// audit must catch exactly that: a child observing after an unpublished
/// relink is the half-patched exposure the plan forbids.
#[must_use]
pub fn planted_skip_publish() -> Vec<ReloadStep> {
    vec![
        ReloadStep::WatchDelta,
        ReloadStep::Rebuild,
        ReloadStep::Relink,
        ReloadStep::Observe,
    ]
}

/// Every way the run lifecycle can fail, naming the step.
#[derive(Debug)]
pub enum RunError {
    /// The build lifecycle (ingest, worker, or storage) failed.
    Driver(String),
    /// The records store the emit published into failed.
    Store(String),
    /// The CAS→image link, reload, or a publish failed.
    Image(String),
    /// The watcher could not serve its seam.
    Watch(String),
    /// A filesystem path the lifecycle owns failed.
    Io(String),
    /// The cycle's own audit caught a violation — a bug in the loop, not
    /// in the build.
    Schedule(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Driver(message) => write!(formatter, "the build lifecycle failed: {message}"),
            Self::Store(message) => write!(formatter, "the records store failed: {message}"),
            Self::Image(message) => write!(formatter, "the image failed: {message}"),
            Self::Watch(message) => write!(formatter, "the watcher failed: {message}"),
            Self::Io(message) => write!(formatter, "{message}"),
            Self::Schedule(message) => {
                write!(
                    formatter,
                    "the reload cycle violated its own audit: {message}"
                )
            }
        }
    }
}

impl std::error::Error for RunError {}

impl From<DriverError> for RunError {
    fn from(error: DriverError) -> Self {
        Self::Driver(error.to_string())
    }
}

impl From<LinkError> for RunError {
    fn from(error: LinkError) -> Self {
        Self::Image(error.to_string())
    }
}

impl From<smelt_cas::Error> for RunError {
    fn from(error: smelt_cas::Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// One executed body's facts: the crate it belongs to, the stable §2.5.6
/// symbol it was published under, and the answer its GOT entry served —
/// `None` where the host cannot execute the linked dialect (the §6 lane
/// honesty: the machine code executes where it executes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutedAnswer {
    /// The crate the body belongs to.
    pub crate_name: String,
    /// The stable symbol id the body is published under.
    pub symbol: u64,
    /// The answer the GOT entry served, when this host executes it.
    pub answer: Option<u32>,
}

/// One §1.4 reload cycle's record: what the watcher named, the steps the
/// cycle walked, the answers the child observed after them, and the
/// image-side step cost (relink + publish + observe — the patch budget's
/// domain; the worker rebuild that precedes it is the compile, not the
/// patch).
#[derive(Clone, Debug)]
pub struct CycleReport {
    /// The paths the watcher named.
    pub changed: Vec<PathBuf>,
    /// The steps in the order the cycle walked them.
    pub steps: Vec<ReloadStep>,
    /// The child's answers after the cycle.
    pub answers: Vec<ExecutedAnswer>,
    /// One outcome row per crate the cycle reloaded: patched, or
    /// failed-with-reason when the patch was refused and the image kept
    /// its previous version.
    pub reloads: Vec<ReloadOutcome>,
    /// The image-side steps' wall time in microseconds (relink + publish
    /// + observe; §2.5.4's patch budget is the plan's derivation here).
    pub image_steps_us: u64,
}

/// Whether the watcher's backend is the real kernel seam or the degraded
/// state the plan names for hosts without one (§2.1: kqueue is a named
/// deferral; the degraded watcher carries the history-lost flag and the
/// coordinator's stat sweep owns the delta instead).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchState {
    /// The kernel backend watches every source file.
    Real,
    /// The backend could not watch; the session reports it honestly and
    /// the loop answers no deltas it did not see.
    Degraded,
}

/// One live `smelt run` session: the image, the watcher, and the child's
/// execution context — the GOT-entry handles created once at start. The
/// loop mutates the image behind them; the handles never re-bind.
pub struct RunSession {
    root: PathBuf,
    units: Vec<UnitOutcome>,
    generation: u64,
    already_built: bool,
    image: Image,
    watcher: Watcher,
    watch_state: WatchState,
    handles: Vec<(String, u64, EntryHandle)>,
    known: LinkedKeys,
    answers: Vec<ExecutedAnswer>,
    /// The §2.1 remembered state the history-lost sweep compares against:
    /// every hot-set file's stat length and content key at the last delta
    /// the loop saw.
    snapshot: BTreeMap<PathBuf, SweepFile>,
    /// How many full stat sweeps the loop walked (the §2.1 rule's count,
    /// for the report).
    sweeps: usize,
    /// The session's answer lease (§2.2.6): held for the whole loop's
    /// lifetime, removed when the session drops.
    lease: Option<crate::gc::LeaseGuard>,
}

impl RunSession {
    /// The cold path (§1.4: "load image, exec"): drive the build
    /// lifecycle, link the emitted ingots into the dev reservation,
    /// create the child's execution context once, and execute.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] naming the step that failed: the build
    /// lifecycle, the records store, the image link, or the watcher's
    /// start.
    pub fn start_at(root: &Path) -> Result<Self, RunError> {
        let report = drive_build(root)?;
        Self::start_at_with_report(root, report)
    }

    /// The cold path over an ALREADY-driven build report: `run_at` builds
    /// once and routes — a bin workspace executes the real binaries, an
    /// image workspace enters here (W37's split, no double build).
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] naming the step that failed: the records
    /// store, the image link, or the watcher's start.
    pub fn start_at_with_report(root: &Path, report: BuildReport) -> Result<Self, RunError> {
        let store = open_records(root)?;
        let mut image = dev_image_for(host_isa())?;
        let mut handles = Vec::new();
        let mut known = LinkedKeys::new();
        for crate_name in crate_order(&report.units) {
            let link = link_crate_ingots(&store, &mut image, &crate_name)?;
            // The W53 executor seam: the covered bodies' overflow edges
            // call the stock panic body through the reserved foreign GOT
            // entry, and the unwind through a forged frame rides the D-08
            // CFI chain — the executing process binds the stock address
            // and registers the linked bodies' chains at their REAL slot
            // addresses (the region offsets are not process VAs).
            register_crate_unwind(&store, &image, &crate_name)?;
            for bound in link.bindings {
                let handle = image.entry_handle(bound.binding.symbol)?;
                handles.push((crate_name.clone(), bound.binding.symbol, handle));
                known.insert(bound.key, bound.binding.symbol);
            }
        }
        bind_stock_panic(&mut image)?;
        let (watcher, watch_state) = watch_sources(root)?;
        let mut session = Self {
            root: root.to_path_buf(),
            units: report.units,
            generation: report.generation,
            already_built: report.already_built,
            image,
            watcher,
            watch_state,
            handles,
            known,
            answers: Vec::new(),
            snapshot: sweep_snapshot(root),
            sweeps: 0,
            lease: None,
        };
        session.answers = session.execute();
        // §2.2.6: the session leases its answer for the loop's whole
        // lifetime; the guard's drop (the session's end) removes the file.
        session.lease = crate::gc::LeaseGuard::hold_answer(root)
            .map_err(|error| RunError::Store(error.to_string()))?;
        Ok(session)
    }

    /// The child's current answers — one per bound body, in link order.
    #[must_use]
    pub fn answers(&self) -> &[ExecutedAnswer] {
        &self.answers
    }

    /// Whether the kernel backend watches every source file. `false` is
    /// the §2.1 history-lost state: the loop's full stat sweep owns the
    /// delta, and every idle poll walks it.
    #[must_use]
    pub fn watch_is_real(&self) -> bool {
        self.watch_state == WatchState::Real
    }

    /// The §2.1 full stat sweep over the run loop's hot set: the union of
    /// the remembered snapshot's paths and the fresh walk's, driven through
    /// the cas core. Returns the save paths the sweep surfaced and adopts
    /// the fresh facts as the remembered state. A real backend that lost
    /// history resumes after the sweep; a lost one keeps the flag — the
    /// sweep owns every turn's delta.
    fn history_sweep(&mut self) -> Vec<PathBuf> {
        self.sweeps += 1;
        let walked = sweep_facts(&self.root);
        let mut union: std::collections::BTreeSet<PathBuf> =
            self.snapshot.keys().cloned().collect();
        let fresh_by_path: BTreeMap<PathBuf, SweepFile> = walked.iter().cloned().collect();
        union.extend(fresh_by_path.keys().cloned());
        let paths: Vec<PathBuf> = union.into_iter().collect();
        let remembered: Vec<(usize, SweepFile)> = paths
            .iter()
            .enumerate()
            .filter_map(|(id, path)| self.snapshot.get(path).map(|fact| (id, *fact)))
            .collect();
        let fresh: Vec<(usize, Option<SweepFile>)> = paths
            .iter()
            .enumerate()
            .map(|(id, path)| (id, fresh_by_path.get(path).copied()))
            .collect();
        let report = drive_sweep(&remembered, &fresh, false);
        debug_assert!(
            report.violations.is_empty(),
            "the honest sweep drive violates nothing: {:?}",
            report.violations
        );
        self.snapshot = fresh_by_path;
        if self.watch_state == WatchState::Real {
            // §2.1: "then resumes" — the backend's events deliver again.
            self.watcher.resume_after_sweep();
        }
        report
            .saves
            .into_iter()
            .map(|id| paths[id].clone())
            .collect()
    }

    /// The live binding of `symbol`: the slot its latest version occupies
    /// and the GOT entry the child loads through.
    ///
    /// # Errors
    ///
    /// Returns [`RunError::Image`] when the symbol is unbound.
    pub fn binding(&self, symbol: u64) -> Result<Binding, RunError> {
        self.image.binding(symbol).map_err(RunError::from)
    }

    /// The code bytes the symbol's current slot serves (the byte-identity
    /// view of what the child executes).
    ///
    /// # Errors
    ///
    /// Returns [`RunError::Image`] when the symbol is unbound or the slot
    /// does not read.
    pub fn slot_code(&self, symbol: u64) -> Result<Vec<u8>, RunError> {
        let bound = self.image.binding(symbol)?;
        let bytes = self.image.code_at(bound.slot_addr, bound.code_len)?;
        Ok(bytes.to_vec())
    }

    /// One §1.4 cycle: wait up to `timeout` for the watcher's delta, then
    /// watch → rebuild → relink → publish → observe. Returns `None` when
    /// no delta arrived (the no-delta wait is the loop's idle turn).
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] naming the step that failed, and
    /// [`RunError::Schedule`] when the cycle's own audit catches it out of
    /// order — the loop never answers from a cycle it cannot vouch for.
    pub fn poll_and_reload(&mut self, timeout: Duration) -> Result<Option<CycleReport>, RunError> {
        let mut changed = self
            .watcher
            .poll(timeout)
            .map_err(|error| RunError::Watch(error.to_string()))?;
        if changed.is_empty() {
            // §2.1: "A watcher 'history lost' flag (event overflow/race)
            // forces a one-time full stat sweep (git racy-clean rule), then
            // resumes." The empty poll is the turn the events could not
            // serve: a history-lost watcher re-derives the delta from the
            // filesystem instead of answering an idle turn it cannot vouch
            // for.
            if !self.watcher.history_lost() {
                return Ok(None);
            }
            changed = self.history_sweep();
            if changed.is_empty() {
                return Ok(None);
            }
        } else {
            // The events delivered: the saved files' current bytes are the
            // remembered state the next sweep compares against.
            for path in &changed {
                self.snapshot.insert(path.clone(), sweep_fact(path));
            }
        }
        let mut steps = vec![ReloadStep::WatchDelta];

        let report = drive_build(&self.root)?;
        self.units = report.units;
        self.generation = report.generation;
        self.already_built = report.already_built;
        steps.push(ReloadStep::Rebuild);

        // The image-side steps' clock starts here: everything before this
        // line is the compile the save caused; the §2.5.4 patch budget's
        // domain is what the image does about it.
        let started = Instant::now();
        let store = open_records(&self.root)?;
        let journal_before = self.image.publish_journal().len();
        let mut mutations = 0_usize;
        // The symbols whose slots this cycle relocated — shared across the
        // crates' reloads, so a caller in crate B follows a callee that
        // moved in crate A (the reload edge's fixpoint set).
        let mut moved: Vec<u64> = Vec::new();
        let mut reloads = Vec::new();
        for crate_name in crate_order(&self.units) {
            let outcome = reload_crate_ingots_outcome(
                &store,
                &mut self.image,
                &crate_name,
                &self.known,
                &mut moved,
            );
            if let Ok(reload) = &outcome.result {
                mutations += reload.linked.len() + reload.patched.len() + reload.republished.len();
                for entry in reload.linked.iter().chain(&reload.patched) {
                    // The child gains an entry for every newly bound body; a
                    // patched body keeps the entry it already holds — the
                    // handle never re-binds, the republish delivers.
                    if self
                        .handles
                        .iter()
                        .all(|(_, symbol, _)| *symbol != entry.binding.symbol)
                    {
                        let handle = self.image.entry_handle(entry.binding.symbol)?;
                        self.handles
                            .push((crate_name.clone(), entry.binding.symbol, handle));
                    }
                    self.known.insert(entry.key, entry.binding.symbol);
                }
            }
            reloads.push(outcome);
        }
        steps.push(ReloadStep::Relink);

        // The publish step is verified, not narrated: every mutation above
        // ends in the §2.5.4 release store, and the journal is the record.
        if mutations > 0 && self.image.publish_journal().len() <= journal_before {
            return Err(RunError::Schedule(
                "the reload mutated the image without publishing (the §2.5.4 \
                 journal did not grow)"
                    .to_owned(),
            ));
        }
        steps.push(ReloadStep::Publish);

        let answers = self.execute();
        self.answers = answers;
        steps.push(ReloadStep::Observe);

        let audit = audit_reload(&steps);
        if !audit.is_clean() {
            return Err(RunError::Schedule(audit.violations().join("; ")));
        }
        Ok(Some(CycleReport {
            changed,
            steps,
            answers: self.answers.clone(),
            reloads,
            image_steps_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        }))
    }

    /// Execute every bound body through its GOT entry — the child's
    /// observation. The handles were created once at start; each call
    /// load-acquires its entry, so a republish delivers through it.
    fn execute(&self) -> Vec<ExecutedAnswer> {
        self.handles
            .iter()
            .map(|(crate_name, symbol, handle)| ExecutedAnswer {
                crate_name: crate_name.clone(),
                symbol: *symbol,
                answer: host_answer(handle),
            })
            .collect()
    }

    /// The report the command prints: the build lifecycle's answer (the
    /// same unit rows `smelt build` renders), then the image section.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt run {}", self.root.display());
        let _ = writeln!(text, "units:  {}", self.units.len());
        for unit in &self.units {
            let _ = writeln!(text, "{}", crate::build::unit_line(unit));
        }
        let _ = writeln!(
            text,
            "generation {} committed{}",
            self.generation,
            if self.already_built {
                " (already built: the stored reads still explain the inputs)"
            } else {
                ""
            }
        );
        let _ = writeln!(
            text,
            "image: {} bindings linked into the {} dev image (§2.5.1, §2.5.6)",
            self.handles.len(),
            host_isa_name(),
        );
        for answer in &self.answers {
            let _ = writeln!(
                text,
                "  {}: symbol {} -> {}",
                answer.crate_name,
                answer.symbol,
                answer
                    .answer
                    .map_or("not executed on this host".to_owned(), |value| value
                        .to_string())
            );
        }
        let _ = writeln!(
            text,
            "watch: {}",
            match self.watch_state {
                WatchState::Real => "the kernel backend watches the source files".to_owned(),
                WatchState::Degraded => {
                    format!(
                        "degraded: the kernel backend is unavailable, the §2.1 \
                         history-lost sweep owns the delta ({} full sweeps)",
                        self.sweeps
                    )
                }
            }
        );
        text
    }
}

/// Run `smelt run` over the working directory and render its report.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`RunError`].
pub fn run() -> Result<String, RunError> {
    let root = std::env::current_dir()
        .map_err(|error| RunError::Io(format!("the working directory is unreadable: {error}")))?;
    run_at(&root)
}

/// Run `smelt run` over an explicit root (the tests' entry, and the
/// example's). Same lifecycle, same report. W37 splits the cold path on
/// the workspace's shape: a workspace whose build scheduled bin units
/// executes the REAL binaries — one spawned child process per bin, its
/// stdout and exit status observed and reported — while an image workspace
/// (the forge emit's ingots) keeps the §1.4 image lifecycle below. The
/// named boundary holds: bin hot-patch is not faked — the dev-image
/// body-GOT executor remains the lib hot-patch path, and a bin workspace's
/// save/edit loop is a later order's business.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`RunError`].
pub fn run_at(root: &Path) -> Result<String, RunError> {
    let report = drive_build(root)?;
    let bins: Vec<&UnitOutcome> = report
        .units
        .iter()
        .filter(|unit| unit.kind == smelt_cas::TargetKind::Bin)
        .collect();
    if !bins.is_empty() {
        let executions = execute_bins_cold(root, &bins)?;
        return Ok(render_bin_cold(root, &report, &executions));
    }
    RunSession::start_at_with_report(root, report).map(|session| session.render())
}

/// One bin unit's cold execution facts (W37): the artifact the build
/// linked, the child's own stdout, and the exit status the child exited
/// with — observed, never simulated. `exit_code` is the numeric status
/// (`Some` when the child exited normally), `success` whether it exited
/// successfully; a signal kill carries neither.
#[derive(Clone, Debug)]
pub struct BinExecution {
    /// The package the bin unit belongs to.
    pub package: String,
    /// The bin's crate name (dashes normalize, exactly as the unit's).
    pub name: String,
    /// The executable the build emitted (the artifact of record).
    pub artifact: PathBuf,
    /// The child's stdout, decoded for the report.
    pub stdout: String,
    /// The numeric exit code, when the child exited normally.
    pub exit_code: Option<i32>,
    /// Whether the child exited successfully.
    pub success: bool,
}

/// Execute every bin unit's real binary cold: spawn the executable as a
/// child process of this command (no shell, no re-execution of the build —
/// the §1.4 cold path's "exec"), capture its stdout, and carry the exit
/// status. A spawn failure is the lifecycle's error; a child that exits
/// nonzero is OBSERVED, not an error — the report carries the status.
///
/// # Errors
///
/// Returns [`RunError::Io`] when a binary fails to start.
fn execute_bins_cold(root: &Path, bins: &[&UnitOutcome]) -> Result<Vec<BinExecution>, RunError> {
    let mut executions = Vec::new();
    for bin in bins {
        let output = std::process::Command::new(&bin.rlib)
            .current_dir(root)
            .output()
            .map_err(|error| {
                RunError::Io(format!(
                    "the binary {} failed to start as a child process: {error}",
                    bin.rlib.display()
                ))
            })?;
        executions.push(BinExecution {
            package: bin.package.clone(),
            name: bin.name.clone(),
            artifact: bin.rlib.clone(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            exit_code: output.status.code(),
            success: output.status.success(),
        });
    }
    Ok(executions)
}

/// The bin workspace's report: the build section (the same unit lines the
/// `build` command prints), then one cold-execution block per spawned
/// child — the child's stdout and its observed exit status.
fn render_bin_cold(root: &Path, report: &BuildReport, executions: &[BinExecution]) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "smelt run {}", root.display());
    let _ = writeln!(text, "units:  {}", report.units.len());
    for unit in &report.units {
        let _ = writeln!(text, "{}", crate::build::unit_line(unit));
    }
    let _ = writeln!(
        text,
        "cold run — the real binaries (one spawned child per bin unit):"
    );
    for execution in executions {
        let status = execution.exit_code.map_or_else(
            || {
                if execution.success {
                    "exit status: success".to_owned()
                } else {
                    "exit status: killed by signal".to_owned()
                }
            },
            |code| format!("exit status: {code}"),
        );
        let _ = writeln!(
            text,
            "  {}::{} ({}) {} | stdout:",
            execution.package,
            execution.name,
            execution.artifact.display(),
            status
        );
        for line in execution.stdout.lines() {
            let _ = writeln!(text, "    {line}");
        }
    }
    let _ = writeln!(
        text,
        "generation {} committed{}",
        report.generation,
        if report.already_built {
            " (already built: the stored reads still explain the inputs)"
        } else {
            ""
        }
    );
    text
}

/// The build lifecycle the run command drives: the §1.4 steps the `build`
/// command drives, with the run's own coordinator pieces — the driver
/// binary and plugin dylib the forge emit needs, and the W12 acceptance's
/// flag the D-04 subset compiles under. The `test` command drives the
/// same lifecycle (the lib sessions' selection records are its §1.4
/// step-2 input).
///
/// # Errors
///
/// Returns the [`RunError`] naming the lifecycle step that failed: the
/// ingest, a worker session, or the records store.
pub fn drive_build(root: &Path) -> Result<BuildReport, RunError> {
    let request = BuildRequest {
        root: root.to_path_buf(),
        workers: worker_count(),
        driver: Some(driver_binary()?),
        plugin: Some(plugin_dylib()?),
        flags: vec![FORGE_FLAG.to_owned()],
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    run_build(&request).map_err(RunError::from)
}

/// The build the `smelt test` flow drives: the STOCK-ARTIFACT DEMAND
/// lifecycle (W46 completion) — the harness sessions that follow compile
/// the crates from real rlibs (`rustc --test --extern dep=<rlib>`), so
/// every covered unit's wave-end resolution keeps its measured stock
/// re-invocation instead of exporting the ingot-link artifact of record.
/// The plugin attempts still run (the selection records the test flow
/// reads ride them); only the artifact of record stays stock.
///
/// The DEFAULT dev flags ride since W53's slice 2: the harness-side suite's
/// semantics are the stock checks-ON semantics (the stock re-invocation
/// compiles with the overflow asserts live), so the covered emits the
/// plugin attempts leave in the evidence store must carry the SAME
/// semantics — the W53 panic edge (the branch-to-call to the stock panic
/// body through the GOT) rather than the W12 `-Cdebug-assertions=no`
/// checks-off shape. The covered emit and the harness binary then agree on
/// every overflow edge — the equivalence the W53 acceptance pins.
///
/// # Errors
///
/// Returns [`RunError`] when the driver binary or the plugin dylib cannot
/// be located/built, or when the build itself fails (the coordinator's
/// compile or store error, carried verbatim).
pub fn drive_build_stock_demand(root: &Path) -> Result<BuildReport, RunError> {
    let request = BuildRequest {
        root: root.to_path_buf(),
        workers: worker_count(),
        driver: Some(driver_binary()?),
        plugin: Some(plugin_dylib()?),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: true,
    };
    run_build(&request).map_err(RunError::from)
}

/// The records store the emit published into (§2.4.4, §2.4.5): beside the
/// arena, named by the coordinator — the same store the W16 link probes.
pub(crate) fn open_records(root: &Path) -> Result<FileStore, RunError> {
    let path = root.join("target/smelt/fallbacks.cas");
    FileStore::open(&path).map_err(|error| RunError::Store(format!("{}: {error}", path.display())))
}

/// The crate link order: the build report's unit order (the scheduler's
/// dependency order), deduplicated by package — callees first, so a
/// caller's relocation patches against an already-published GOT entry.
pub(crate) fn crate_order(units: &[UnitOutcome]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for unit in units {
        if !seen.contains(&unit.package) {
            seen.push(unit.package.clone());
        }
    }
    seen
}

/// The watcher over the fixture's sources: every `.rs` and `.toml` file
/// under the root (never `target/`). A backend that cannot watch degrades
/// to the §2.1 history-lost state instead of pretending.
fn watch_sources(root: &Path) -> Result<(Watcher, WatchState), RunError> {
    let mut watcher = Watcher::new().map_err(|error| RunError::Watch(error.to_string()))?;
    let files: Vec<PathBuf> = source_files(root).collect();
    let bound_count = files
        .iter()
        .filter(|path| watcher.add(path).is_ok())
        .count();
    if bound_count == files.len() && !files.is_empty() {
        Ok((watcher, WatchState::Real))
    } else {
        watcher.mark_history_lost();
        Ok((watcher, WatchState::Degraded))
    }
}

/// The source files the watcher registers: `.rs` and `.toml` under the
/// root, `target/` excluded (the build's own writes are not edits).
fn source_files(root: &Path) -> impl Iterator<Item = PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_none_or(|name| name != "target") {
                    walk(&path, out);
                }
            } else if path
                .extension()
                .is_some_and(|extension| extension == "rs" || extension == "toml")
            {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    files.sort();
    files.into_iter()
}

/// The §2.1 remembered state one file contributes: its stat length, and —
/// when the bytes could be read — the content key. A file this process
/// cannot read keeps the stat-only fact; the sweep decides on the stat
/// alone and counts it, never claiming a vouch.
fn sweep_fact(path: &Path) -> SweepFile {
    let len = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let key = std::fs::read(path)
        .ok()
        .map(|bytes| smelt_cas::Key::of(&bytes));
    SweepFile { len, key }
}

/// The fresh stat pass over the run loop's hot set (the `.rs` and `.toml`
/// files, `target/` excluded): one fact per file, in sorted path order.
fn sweep_facts(root: &Path) -> Vec<(PathBuf, SweepFile)> {
    source_files(root)
        .map(|path| {
            let fact = sweep_fact(&path);
            (path, fact)
        })
        .collect()
}

/// The remembered state the loop starts from: the hot set as the cold
/// build's answer left it.
fn sweep_snapshot(root: &Path) -> BTreeMap<PathBuf, SweepFile> {
    sweep_facts(root).into_iter().collect()
}

/// The pool size: the machine's parallelism (the engine clamps to the
/// units it schedules, exactly as the build command's does).
pub(crate) fn worker_count() -> usize {
    std::thread::available_parallelism().map_or(2, std::num::NonZero::get)
}

/// The §2.5.3 patching dialect this host executes: the image serves the
/// machine code its lane runs (§6).
#[must_use]
pub fn host_isa() -> Isa {
    if cfg!(target_arch = "x86_64") {
        Isa::X86_64
    } else {
        Isa::Aarch64
    }
}

/// The dialect's display name for the report.
fn host_isa_name() -> &'static str {
    match host_isa() {
        Isa::X86_64 => "x86-64",
        Isa::Aarch64 => "aarch64",
    }
}

/// Execute one bound body where this host runs its dialect; `None` where
/// it does not (the §6 lane honesty, carried into the answers).
pub(crate) fn host_answer(handle: &EntryHandle) -> Option<u32> {
    if cfg!(target_arch = "x86_64") {
        Some(handle.call_x86_64())
    } else if cfg!(target_arch = "aarch64") {
        Some(handle.call_aarch64())
    } else {
        None
    }
}

/// The driver binary the lifecycle spawns: beside the workspace target
/// dir this binary was built from, rebuilt on demand (cargo is a no-op
/// when fresh, and a stale binary would handshake with an old protocol
/// version — the W16 acceptance's own rule).
pub(crate) fn driver_binary() -> Result<PathBuf, RunError> {
    if let Some(driver) = std::env::var_os("SMELT_DRIVER_BINARY") {
        let driver = PathBuf::from(driver);
        return if driver.is_file() {
            Ok(driver)
        } else {
            Err(RunError::Io(format!(
                "the driver binary named by SMELT_DRIVER_BINARY is missing: {}",
                driver.display()
            )))
        };
    }
    let target = workspace_target();
    let driver = target.join("smelt-driver");
    if !artifact_is_fresh(&driver, &workspace_root().join("crates/smelt-driver/src")) {
        build_workspace_member(&["-p", "smelt-driver", "--bin", "smelt-driver"])?;
    }
    if driver.is_file() {
        Ok(driver)
    } else {
        Err(RunError::Io(format!(
            "the driver binary is missing after the build: {}",
            driver.display()
        )))
    }
}

/// The plugin dylib the forge emit needs (§2.4.1): beside the driver
/// binary, rebuilt on demand.
pub(crate) fn plugin_dylib() -> Result<PathBuf, RunError> {
    let target = workspace_target();
    let plugin = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    if !artifact_is_fresh(&plugin, &workspace_root().join("crates/smelt-codegen/src")) {
        build_workspace_member(&["-p", "smelt-codegen"])?;
    }
    if plugin.is_file() {
        Ok(plugin)
    } else {
        Err(RunError::Io(format!(
            "the plugin dylib is missing after the build: {}",
            plugin.display()
        )))
    }
}

/// The cargo profile this binary was built under: the profile dir and
/// cargo flags the driver and plugin artifacts follow, so a release
/// `smelt` never mixes in debug artifacts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuildProfile {
    Debug,
    Release,
}

impl BuildProfile {
    /// The profile the running binary was built with (`debug_assertions`
    /// is on for `debug` and off for `release`).
    fn current() -> Self {
        if cfg!(debug_assertions) {
            Self::Debug
        } else {
            Self::Release
        }
    }

    /// The cargo target profile directory name.
    fn dir_name(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
        }
    }

    /// The flags `cargo build` takes to select this profile.
    fn cargo_flags(self) -> &'static [&'static str] {
        match self {
            Self::Debug => &[],
            Self::Release => &["--release"],
        }
    }
}

/// The `target/<profile>` dir for `root` and `profile`.
fn profile_target(root: &Path, profile: BuildProfile) -> PathBuf {
    root.join("target").join(profile.dir_name())
}

/// Build a workspace member: `cargo build` at the workspace root this
/// binary was compiled from (the same discovery the xtask binary uses),
/// under the same profile this binary was built with.
pub(crate) fn build_workspace_member(args: &[&str]) -> Result<(), RunError> {
    let root = workspace_root();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let status = std::process::Command::new(cargo)
        .args(["build"])
        .args(BuildProfile::current().cargo_flags())
        .args(args)
        .current_dir(&root)
        .status()
        .map_err(|error| RunError::Io(format!("cargo build failed to start: {error}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(RunError::Io(format!(
            "cargo build {} failed: {}",
            args.join(" "),
            root.display()
        )))
    }
}

/// The workspace root this binary was compiled from.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Whether `artifact` exists and no file under `sources` is newer than it.
/// A missing artifact or an empty source tree answers false, so the build
/// runs exactly as it always did; a fresh artifact skips the cargo
/// invocation the warm path was paying for nothing (W101).
fn artifact_is_fresh(artifact: &Path, sources: &Path) -> bool {
    let Ok(built) = std::fs::metadata(artifact).and_then(|meta| meta.modified()) else {
        return false;
    };
    let mut stack = vec![sources.to_path_buf()];
    let mut seen_any = false;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(path);
                continue;
            }
            seen_any = true;
            if std::fs::metadata(&path)
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified > built)
            {
                return false;
            }
        }
    }
    seen_any
}

/// The workspace's `target/<profile>` dir for the profile this binary
/// was built with, from the crate it was compiled from (compile-time
/// discovery: the CLI is a workspace artifact, the same rule the xtask
/// binary's `workspace_root` follows).
pub(crate) fn workspace_target() -> PathBuf {
    profile_target(&workspace_root(), BuildProfile::current())
}

#[cfg(test)]
mod profile_tests {
    use super::{BuildProfile, Path, PathBuf, profile_target, workspace_target};

    #[test]
    fn debug_profile_targets_debug_without_cargo_flags() {
        let profile = BuildProfile::Debug;
        assert_eq!(profile.dir_name(), "debug");
        assert_eq!(profile.cargo_flags(), &[] as &[&str]);
        assert_eq!(
            profile_target(Path::new("/repo"), profile),
            PathBuf::from("/repo/target/debug")
        );
    }

    #[test]
    fn release_profile_targets_release_with_release_flag() {
        let profile = BuildProfile::Release;
        assert_eq!(profile.dir_name(), "release");
        assert_eq!(profile.cargo_flags(), ["--release"]);
        assert_eq!(
            profile_target(Path::new("/repo"), profile),
            PathBuf::from("/repo/target/release")
        );
    }

    #[test]
    fn current_profile_matches_the_profile_this_test_binary_was_built_with() {
        let expected = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        assert_eq!(BuildProfile::current().dir_name(), expected);
        assert!(workspace_target().ends_with(expected));
    }
}
