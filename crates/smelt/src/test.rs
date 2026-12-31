//! The `smelt test` command: §1.4's test lifecycle, steps 2–4 (§5 W27).
//!
//! > "TEST SELECTION: rerun only tests whose entered-code-identity set
//! >  intersects the changed set (blaze-style postings: code→tests reverse
//! >  index). … selected tests: build test image (same peregrine path as
//! >  run), execute via a fork-server (one process per test), parallel,
//! >  with timeouts + retries. … write test-result records keyed by (test
//! >  base key, entered `CodeId`s, outside-reads). Deterministic: same
//! >  inputs → same stored verdict."
//!
//! The decision layer is the cas selection + executor cores
//! ([`smelt_cas::select`], [`smelt_cas::drive_exec`]); this module is the
//! command's real edge around them, per the plan's placement rule (§0:
//! existing cas cores wrapped with the real I/O edge):
//!
//! * **build** — the same §1.4 build lifecycle the `run` command drives
//!   (the real worker pool, the real plugin attempt: the lib sessions'
//!   selection records land in the records store through W26's writer);
//! * **changed set** — the lib records diff against the run's own
//!   baseline records (written back at the end of every run under the
//!   run's own domain label), so `smelt test` needs no prior test run in
//!   the same session and a first run selects the whole suite;
//! * **postings** — one real `rustc --test` harness session per crate
//!   with the plugin loaded (the W26 acceptance's argv shape and handle
//!   env): the `#[test]` markers' entered sets, cross-crate callees
//!   resolved from the dependency's own record. The sessions exit nonzero
//!   by design — the plugin's fallback abort *is* the recorded §2.4.5
//!   verdict;
//! * **the binaries** — the §2.4.5 stock re-invocation: one real
//!   `rustc --test` session per crate *without* the plugin produces the
//!   harness binary the fork-server's children exec (the stock artifact
//!   of record rule);
//! * **execution** — the fork-server ([`crate::fork_server`]): resident
//!   server processes, one forked child per attempt, one attempt in
//!   flight per server (`width` servers = parallel attempts), the
//!   deadline kill, and the retry budget feeding
//!   [`smelt_cas::drive_exec`];
//! * **records** — the step-4 records land in the store under
//!   [`Tag::TestResult`]; unchanged tests (and the run's report) read the
//!   stored verdict back. The command never serves a verdict it has no
//!   record for: a test whose result key is unanswered runs even when the
//!   postings did not select it.
//!
//! The run's honest boundary: the stock harness child's own file reads
//! are not instrumented at this slice, so the outside-reads set a spec
//! carries is empty — the key still folds it (the planted control below
//! proves the fold has teeth, and a later slice's instrumented reads
//! plug into the same [`TestSpec`] without a key-format change).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use smelt_cas::{
    Attempt, CodeId, ExecViolation, FileStore, Graph, Ingot, Lockfile, Manifest, Outcome, Postings,
    Record, RelocKind, SelectionRecord, Store, Tag, TargetKind, TestSpec, Verdict,
    covered_emit_key, drive_exec, harness_selection_key, harness_session_key, result_key, select,
    selection_key, test_key,
};
use smelt_engine::{BuildReport, DriverError};
use smelt_image::{
    IngotBinding, bind_stock_panic, dev_image_for, host_isa, link_crate_ingots_mixed,
    register_crate_unwind,
};

use crate::fork_server::{AttemptRequest, ForkServerPool};
use crate::gc::LeaseGuard;

/// The domain label the run's own baseline records live under: the lib
/// selection records' diff partner for the next run's changed set. The
/// plugin's live records (the same store, the crate-discriminated
/// [`selection_key`]) are this run's *current* side — the baseline is the
/// test command's own copy of what the previous run saw.
pub const BASELINE_LABEL: &str = "smelt test baseline 1";

/// The retry budget per test (§1.4 step 3: "timeouts + retries"): each
/// hung attempt consumes one unit; a `Pass` or `Fail` decides
/// immediately — the executor core's own semantics.
pub const DEFAULT_ATTEMPT_BUDGET: u32 = 2;

/// The per-attempt deadline a forked child may run before the server
/// kills it (the fork-server's real `kill(SIGKILL)` edge).
pub const DEFAULT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// The run's knobs: the fork-server's deadline and retry budget, and how
/// many resident servers (hence parallel attempts) the pool spawns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TestOptions {
    /// One forked child's deadline before the server kills it.
    pub attempt_timeout: Duration,
    /// Hung attempts a test may spend before its verdict is
    /// [`Verdict::Timeout`].
    pub attempt_budget: u32,
    /// Resident fork-server processes; this many tests run in parallel.
    pub servers: usize,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            attempt_timeout: DEFAULT_ATTEMPT_TIMEOUT,
            attempt_budget: DEFAULT_ATTEMPT_BUDGET,
            servers: std::thread::available_parallelism().map_or(2, std::num::NonZero::get),
        }
    }
}

/// The command's failure surface. Usage mistakes never reach here — the
/// parser refuses them first (§2.1's exit contract: 1 for command
/// failure, 3 for store corruption detected).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestError {
    /// A filesystem path the command owns failed.
    Io(String),
    /// The build lifecycle (ingest, worker, or storage) failed.
    Driver(String),
    /// The records store refused an operation that is not corruption.
    Store(String),
    /// The store's bytes are torn or inconsistent: reported, never served
    /// (§3.6 invariant 5). The CLI maps this to exit 3.
    Corruption(String),
    /// The executor oracle caught the run violating its own contract
    /// (process reuse, verdict drift, an unrecorded test) — the run's
    /// answer is refused.
    Exec(String),
}

impl TestError {
    /// Whether the failure is store corruption: the §2.1 contract's exit-3
    /// class ("store corruption detected (never serve wrong bytes, INV-05)").
    #[must_use]
    pub fn is_corruption(&self) -> bool {
        matches!(self, Self::Corruption(_))
    }
}

impl fmt::Display for TestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "{message}"),
            Self::Driver(message) => write!(formatter, "the build lifecycle failed: {message}"),
            Self::Store(message) => write!(formatter, "the records store failed: {message}"),
            Self::Corruption(message) => {
                write!(formatter, "store corruption detected: {message}")
            }
            Self::Exec(message) => {
                write!(
                    formatter,
                    "the executor oracle caught a violation: {message}"
                )
            }
        }
    }
}

impl std::error::Error for TestError {}

impl From<smelt_cas::Error> for TestError {
    fn from(error: smelt_cas::Error) -> Self {
        match error {
            // INV-05's class: torn or inconsistent bytes are corruption.
            smelt_cas::Error::Torn
            | smelt_cas::Error::Integrity
            | smelt_cas::Error::BadCrc
            | smelt_cas::Error::BadMagic
            | smelt_cas::Error::WrongBytes
            | smelt_cas::Error::Truncated => Self::Corruption(error.to_string()),
            other => Self::Store(other.to_string()),
        }
    }
}

impl From<DriverError> for TestError {
    fn from(error: DriverError) -> Self {
        Self::Driver(error.to_string())
    }
}

impl From<crate::run::RunError> for TestError {
    fn from(error: crate::run::RunError) -> Self {
        match error {
            // The shared build lifecycle's step names carry over.
            crate::run::RunError::Io(message) => Self::Io(message),
            crate::run::RunError::Schedule(message) => Self::Driver(message),
            other => Self::Driver(other.to_string()),
        }
    }
}

fn io_failure(what: &str, error: &std::io::Error) -> TestError {
    TestError::Io(format!("{what}: {error}"))
}

/// One runnable test: the crate whose harness binary serves it, the
/// test's report spelling, and the entered-code set its harness session
/// recorded.
struct Runnable {
    crate_name: String,
    test_name: String,
    spec: TestSpec,
    /// The crate's harness binary (W106: the content key's own output
    /// directory, so the fork-server execs exactly the bytes this run
    /// compiled).
    binary: PathBuf,
}

/// The §5 W27 control's planted mutation: the same spec with the
/// outside-reads dropped from its step-4 key tuple. Fed through
/// [`drive_exec`], two generations that differ only in outside reads
/// collapse onto one result key, and a verdict that flips under it is the
/// stale-verdict exposure the plan's control names — the executor oracle
/// must catch it ([`ExecViolation::VerdictDrift`]).
#[must_use]
pub fn planted_skip_outside_reads(spec: &TestSpec) -> TestSpec {
    TestSpec {
        test: spec.test,
        entered: spec.entered.clone(),
        outside: Vec::new(),
    }
}

/// Run `smelt test` over the working directory and render its report.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`TestError`].
pub fn run() -> Result<String, TestError> {
    let root = std::env::current_dir()
        .map_err(|error| io_failure("the working directory is unreadable", &error))?;
    run_at(&root)
}

/// Run `smelt test --json` in the current directory: the same lifecycle,
/// one schema'd JSON object instead of the text report (W96).
///
/// # Errors
///
/// Returns the failing lifecycle step's [`TestError`].
pub fn run_json() -> Result<String, TestError> {
    let root = std::env::current_dir()
        .map_err(|error| io_failure("the working directory is unreadable", &error))?;
    run_at_with_json(&root, &TestOptions::default())
}

/// Run `smelt test` over an explicit root (the tests' entry, and the
/// example's). Same lifecycle, same report.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`TestError`].
pub fn run_at(root: &Path) -> Result<String, TestError> {
    run_at_with(root, &TestOptions::default())
}

/// Run `smelt test` with explicit fork-server options (the acceptance's
/// short-deadline entry).
///
/// # Errors
///
/// Returns the failing lifecycle step's [`TestError`].
pub fn run_at_with(root: &Path, options: &TestOptions) -> Result<String, TestError> {
    run_inner(root, options, false)
}

/// Run `smelt test` and render the answer as one schema'd JSON object
/// (`schema/cli.v1.json`'s `test` entry, W96).
///
/// # Errors
///
/// Returns the failing lifecycle step's [`TestError`].
pub fn run_at_with_json(root: &Path, options: &TestOptions) -> Result<String, TestError> {
    run_inner(root, options, true)
}

/// The shared lifecycle body: `json` picks the answer's rendering only —
/// every step, every record and every verdict is the same run.
fn run_inner(root: &Path, options: &TestOptions, json: bool) -> Result<String, TestError> {
    // §1.4 step 2's inputs start with the build lifecycle: the lib
    // sessions' selection records are the changed set's current side.
    let report = crate::run::drive_build_stock_demand(root)?;
    let mut store = crate::run::open_records(root)?;
    let crates = crate::run::crate_order(&report.units);

    let current = current_selections(&store, &crates)?;
    let changed = changed_identities(&store, &current)?;

    // The harness sessions' entered sets (the postings' source) and the
    // stock re-invocations' binaries, per the §2.4.5 contract.
    let plugin = crate::run::plugin_dylib()?;
    let targets = harness_targets(root, &crates, &plugin)?;
    let harness = harness_selections(&mut store, root, &plugin, &targets)?;
    let binaries = fallback_binaries(root, &targets)?;

    // Fold the postings and answer the §1.4 step-2 selection.
    let mut postings = Postings::new();
    for record in harness.values() {
        for test in record.test_keys() {
            let entered = record.entered_of(&test).unwrap_or_default();
            postings.record(test, &entered);
        }
    }
    let selected: std::collections::BTreeSet<smelt_cas::Key> =
        select(&postings, &changed).into_iter().collect();

    let runnable = runnable_tests(&mut store, &targets, &harness, &binaries)?;
    let total = runnable.len();

    // The step-4 keys and the prior records: the stored verdicts the run
    // may serve, and the drift audit's comparison side.
    let mut prior: Vec<Record> = Vec::new();
    let mut stored: BTreeMap<smelt_cas::Key, Record> = BTreeMap::new();
    for test in &runnable {
        let key = result_key(test.spec.test, &test.spec.entered, &test.spec.outside);
        if let Some((_, bytes)) = store.get(&key)? {
            let record = Record::decode(&bytes)?;
            prior.push(record);
            stored.insert(key, record);
        }
    }

    // The rerun set: the postings' selection, plus every test whose
    // current result key has no stored verdict — the command never serves
    // a verdict it has no record for.
    let mut rerun: Vec<&Runnable> = Vec::new();
    for test in &runnable {
        let key = result_key(test.spec.test, &test.spec.entered, &test.spec.outside);
        if selected.contains(&test.spec.test) || !stored.contains_key(&key) {
            rerun.push(test);
        }
    }

    // §1.4 step 3: the fork-server. Attempts land per test until the
    // verdict decides or the retry budget is spent.
    let attempts = execute(options, &rerun)?;

    // The covered crates' image ride (W53 slice 2): the emitted ingots
    // link into the dev image with the stock panic body bound — the same
    // §1.4 image lifecycle the run command drives (W20: "build test image
    // (same peregrine path as run)") — and the probe's answers ride the
    // report. A link or binding refusal degrades to a reported line (R5),
    // never silently.
    let ride = covered_image_ride(&store, &crates);

    // §1.4 step 4: the executor core decides the verdicts, audits the
    // isolation and determinism contracts, and writes the records.
    let specs: Vec<TestSpec> = rerun.iter().map(|test| test.spec.clone()).collect();
    let exec = drive_exec(&specs, &attempts, options.attempt_budget, &prior);
    if !exec.violations.is_empty() {
        let lines: Vec<String> = exec
            .violations
            .iter()
            .copied()
            .map(violation_line)
            .collect();
        return Err(TestError::Exec(lines.join("; ")));
    }

    // The answer: every new record into the store, the run's baseline
    // records beside them, one commit — then the answer lease (§2.2.6:
    // gc's roots are the live leases and the checkout answers; a lease
    // failure is reported, never silent).
    let mut roots: Vec<smelt_cas::Key> = Vec::new();
    for record in &exec.records {
        record.write(&mut store)?;
        roots.push(record.key);
    }
    for (crate_name, record) in &current {
        let encoded = record.encode().map_err(|error| {
            TestError::Store(format!("the baseline record failed to encode: {error}"))
        })?;
        let baseline = baseline_key(crate_name);
        store.insert(baseline, Tag::Selection.pack(false), &encoded)?;
        roots.push(baseline);
    }
    let generation = store.commit()?;
    store.flush()?;
    let _lease =
        LeaseGuard::hold_answer(root).map_err(|error| TestError::Store(error.to_string()))?;

    let context = RenderContext {
        root,
        report: &report,
        changed: changed.len(),
        total,
        ran: rerun.len(),
        runnable: &runnable,
        fresh: &exec.records,
        stored: &stored,
        options,
        generation,
        ride: &ride,
    };
    Ok(if json {
        render_json(&context)
    } else {
        render(&context)
    })
}

/// The JSON rendering of the same answer (W96): the counts, then one row
/// per test — the rerun set with its fresh verdict and attempts, the
/// stored set with the verdict its record carries.
fn render_json(context: &RenderContext<'_>) -> String {
    use crate::json::JsonValue;
    let verdicts: BTreeMap<smelt_cas::Key, (Verdict, u32)> = context
        .fresh
        .iter()
        .map(|record| (record.test, (record.verdict, record.attempts)))
        .collect();
    let rows: Vec<JsonValue> = context
        .runnable
        .iter()
        .map(|test| {
            if let Some((verdict, attempts)) = verdicts.get(&test.spec.test) {
                JsonValue::Object(vec![
                    ("crate".to_owned(), JsonValue::Str(test.crate_name.clone())),
                    ("name".to_owned(), JsonValue::Str(test.test_name.clone())),
                    ("status".to_owned(), JsonValue::Str("ran".to_owned())),
                    (
                        "verdict".to_owned(),
                        JsonValue::Str(verdict_word(*verdict).to_owned()),
                    ),
                    ("attempts".to_owned(), JsonValue::Uint(u64::from(*attempts))),
                ])
            } else {
                let key = result_key(test.spec.test, &test.spec.entered, &test.spec.outside);
                let verdict = context.stored.get(&key).map_or(JsonValue::Null, |record| {
                    JsonValue::Str(verdict_word(record.verdict).to_owned())
                });
                JsonValue::Object(vec![
                    ("crate".to_owned(), JsonValue::Str(test.crate_name.clone())),
                    ("name".to_owned(), JsonValue::Str(test.test_name.clone())),
                    ("status".to_owned(), JsonValue::Str("stored".to_owned())),
                    ("verdict".to_owned(), verdict),
                    ("attempts".to_owned(), JsonValue::Null),
                ])
            }
        })
        .collect();
    let object = JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("test".to_owned())),
        (
            "root".to_owned(),
            JsonValue::Str(context.root.display().to_string()),
        ),
        (
            "units".to_owned(),
            JsonValue::Uint(u64::try_from(context.report.units.len()).unwrap_or(u64::MAX)),
        ),
        (
            "changed".to_owned(),
            JsonValue::Uint(u64::try_from(context.changed).unwrap_or(u64::MAX)),
        ),
        (
            "selected".to_owned(),
            JsonValue::Uint(u64::try_from(context.ran).unwrap_or(u64::MAX)),
        ),
        (
            "total".to_owned(),
            JsonValue::Uint(u64::try_from(context.total).unwrap_or(u64::MAX)),
        ),
        ("tests".to_owned(), JsonValue::Array(rows)),
    ]);
    format!("{object}\n")
}

/// The covered bodies safe for the test-path probe: bodies whose
/// transitive call graph names no pending foreign extern (only the stock
/// panic seam is bound by [`bind_stock_panic`]). A mixed harness build can
/// cover a test body that calls `core::panicking::assert_failed` or another
/// LLVM-tier helper; linking it is fine (the mixed link reserves its GOT
/// entry), but calling it under the two-word probe would enter an unbound
/// slot, so the probe rides only the bodies whose calls all resolve.
fn probe_safe_symbols(
    store: &FileStore,
    bindings: &[IngotBinding],
    externs: &[u64],
) -> BTreeSet<u64> {
    const UNREADABLE: u64 = u64::MAX;
    let mut graph: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for bound in bindings {
        let targets = store
            .get(&bound.key)
            .ok()
            .flatten()
            .and_then(|(_, bytes)| Ingot::from_bytes(&bytes).ok())
            .map_or_else(
                || vec![UNREADABLE],
                |ingot| {
                    ingot
                        .relocs()
                        .iter()
                        .filter(|reloc| reloc.kind_enum().is_some_and(RelocKind::is_got_call))
                        .map(|reloc| reloc.target)
                        .collect()
                },
            );
        graph.insert(bound.binding.symbol, targets);
    }
    let mut unsafe_symbols: BTreeSet<u64> = externs.iter().copied().collect();
    unsafe_symbols.insert(UNREADABLE);
    // Probe only leaf bodies of the index: a body that calls another
    // covered body can take that callee's panic edge while the probe's
    // two-word call stack has no registered frame for the nested unwind on
    // x86-64 (the stock panic initiation aborts). The callee itself stays
    // probeable; the cross-crate calls (libb -> liba) are bound in the
    // image and are not edges of this index's graph.
    let defined: BTreeSet<u64> = graph.keys().copied().collect();
    for (symbol, targets) in &graph {
        if targets.iter().any(|target| defined.contains(target)) {
            unsafe_symbols.insert(*symbol);
        }
    }
    loop {
        let mut changed = false;
        for (symbol, targets) in &graph {
            if !unsafe_symbols.contains(symbol)
                && targets.iter().any(|target| unsafe_symbols.contains(target))
            {
                unsafe_symbols.insert(*symbol);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    graph
        .keys()
        .filter(|symbol| !unsafe_symbols.contains(symbol))
        .copied()
        .collect()
}

/// The covered crates' image ride (the W53 slice-2 executor seam in the
/// test path): every covered crate's emitted ingots — the plugin attempt's
/// records, the W53 panic edges included — link into the dev image (the
/// §1.4 image lifecycle the run command drives), the linked bodies' D-08
/// CFI chains register at their REAL slot addresses, and the stock panic
/// body binds to the reserved foreign GOT entry the covered overflow edges
/// call through. Each covered body is then probed through the GOT with the
/// run command's fixed two-word convention; a body that takes its overflow
/// edge reports the STOCK message class its panic raised (caught
/// in-process — the `catch_unwind` equivalence the W53 acceptance names).
///
/// The ride is observational: a refusal degrades to a reported line (R5's
/// degradation honesty), never silently, and never into a suite verdict.
fn covered_image_ride(store: &FileStore, crates: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut covered: Vec<&String> = Vec::new();
    for crate_name in crates {
        let is_covered = matches!(
            store
                .get(&covered_emit_key(crate_name))
                .ok()
                .flatten()
                .and_then(|(tag, _)| Tag::unpack(tag)),
            Some((Tag::CoveredEmit, _))
        );
        if is_covered {
            covered.push(crate_name);
        }
    }
    if covered.is_empty() {
        return lines;
    }
    let Ok(mut image) = dev_image_for(host_isa()) else {
        lines.push("covered image ride: the dev image did not map on this host".to_owned());
        return lines;
    };
    let mut handles: Vec<(String, u64, smelt_cas::EntryHandle)> = Vec::new();
    for crate_name in covered {
        match link_crate_ingots_mixed(store, &mut image, crate_name) {
            Ok(link) => {
                let safe = probe_safe_symbols(store, &link.link.bindings, &link.externs);
                for bound in link.link.bindings {
                    if !safe.contains(&bound.binding.symbol) {
                        continue;
                    }
                    match image.entry_handle(bound.binding.symbol) {
                        Ok(handle) => {
                            handles.push((crate_name.clone(), bound.binding.symbol, handle));
                        }
                        Err(error) => lines.push(format!(
                            "  {crate_name}: symbol {} did not publish: {error}",
                            bound.binding.symbol
                        )),
                    }
                }
                if let Err(error) = register_crate_unwind(store, &image, crate_name) {
                    lines.push(format!(
                        "  {crate_name}: the D-08 chains did not register: {error}"
                    ));
                }
            }
            Err(error) => lines.push(format!(
                "  {crate_name}: the covered ingots did not link: {error}"
            )),
        }
    }
    if let Err(error) = bind_stock_panic(&mut image) {
        lines.push(format!(
            "covered image ride: the stock panic body did not bind: {error}"
        ));
        return lines;
    }
    lines.push(format!(
        "covered image ride: {} covered bodies bound, the stock panic extern bound (W53)",
        handles.len()
    ));
    for (crate_name, symbol, handle) in &handles {
        let answer = probe_body(handle);
        lines.push(format!("  {crate_name}: symbol {symbol} -> {answer}"));
    }
    lines
}

/// One body's probe answer (the run command's execution convention): the
/// returned word where the lane executes the two-word form, the caught
/// panic's message where the body took its panic edge, and the honest
/// not-executed report where the lane cannot run the dialect. The pair is
/// the W53 differential's own overflow pair — an add-shaped covered body
/// takes its panic edge under the probe (the stock message class, caught
/// in-process), and its non-overflow neighbours answer with their values,
/// which is the no-silent-wrapping lever's test-path control.
fn probe_body(handle: &smelt_cas::EntryHandle) -> String {
    let pair = (i64::MAX as u64, 1_u64);
    let outcome = if cfg!(target_arch = "x86_64") {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle.call_x86_64_words(pair.0, pair.1)
        }))
        .map_err(Some)
    } else if cfg!(target_arch = "aarch64") {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle.call_aarch64_words(pair.0, pair.1)
        }))
        .map_err(Some)
    } else {
        Err(None)
    };
    match outcome {
        Ok(value) => value.to_string(),
        Err(Some(payload)) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
            match message {
                Some(message) => format!("panic: {message}"),
                None => "panic (a non-string payload)".to_owned(),
            }
        }
        Err(None) => "not executed on this host".to_owned(),
    }
}

/// The baseline key: the run's own copy of a crate's last-seen selection
/// record, under the run's domain label.
fn baseline_key(crate_name: &str) -> smelt_cas::Key {
    smelt_cas::Key::domain(BASELINE_LABEL, &[crate_name.as_bytes()])
}

/// The crates' current (this build's) lib selection records.
fn current_selections(
    store: &FileStore,
    crates: &[String],
) -> Result<BTreeMap<String, SelectionRecord>, TestError> {
    let mut records = BTreeMap::new();
    for crate_name in crates {
        if let Some((_, bytes)) = store.get(&selection_key(crate_name))? {
            let record = SelectionRecord::decode(&bytes)?;
            records.insert(crate_name.clone(), record);
        }
    }
    Ok(records)
}

/// The changed code identities: each crate's current record diffed
/// against the baseline the previous run wrote. A crate with no baseline
/// (the first run) contributes its whole binding set — the suite runs
/// once before there is anything to serve from the store.
fn changed_identities(
    store: &FileStore,
    current: &BTreeMap<String, SelectionRecord>,
) -> Result<Vec<CodeId>, TestError> {
    let mut changed = Vec::new();
    for (crate_name, record) in current {
        let previous = match store.get(&baseline_key(crate_name))? {
            Some((_, bytes)) => SelectionRecord::decode(&bytes)?,
            None => SelectionRecord::new(Vec::new(), Vec::new(), Vec::new()),
        };
        changed.extend(record.changed(&previous));
    }
    changed.sort_unstable();
    changed.dedup();
    Ok(changed)
}

/// One crate's `--test` session inputs (W106): the content key the stored
/// harness record and the harness binary ride, and the argv both sessions
/// compile with. The key owns the sessions' output directory, so a binary
/// a previous run produced is reused only for the bytes that produced it.
struct HarnessTarget {
    crate_name: String,
    key: smelt_cas::Key,
    args: Vec<String>,
    binary: PathBuf,
}

/// The per-crate harness targets (W106): every crate's source tree, its
/// direct dependency rlibs and the plugin dylib's identity fold into one
/// content key, and the sessions compile into that key's own directory.
fn harness_targets(
    root: &Path,
    crates: &[String],
    plugin: &Path,
) -> Result<Vec<HarnessTarget>, TestError> {
    let base = harness_dir(root)?;
    let graph = ingest_graph(root).ok();
    let mut targets = Vec::new();
    for crate_name in crates {
        let dependencies = graph
            .as_ref()
            .map_or_else(Vec::new, |graph| direct_dependencies(graph, crate_name));
        let inputs = harness_input_digest(root, crate_name, plugin, &dependencies)?;
        let key = harness_session_key(crate_name, &inputs);
        let out = base.join(key.to_string().chars().take(16).collect::<String>());
        std::fs::create_dir_all(&out)
            .map_err(|error| io_failure("the harness dir failed", &error))?;
        targets.push(HarnessTarget {
            crate_name: crate_name.clone(),
            key,
            args: harness_args(root, crate_name, &out, &dependencies),
            binary: out.join(crate_name),
        });
    }
    Ok(targets)
}

/// The content digest of one crate's harness inputs (W106): the crate's
/// source tree, its direct dependency rlibs' bytes, and the plugin
/// dylib's length + modification stamp. A session that answers exactly
/// these bytes is the answer for the next run too.
fn harness_input_digest(
    root: &Path,
    crate_name: &str,
    plugin: &Path,
    dependencies: &[String],
) -> Result<smelt_cas::Key, TestError> {
    let mut hasher = blake3::Hasher::new();
    feed(&mut hasher, crate_name.as_bytes());
    let mut sources = Vec::new();
    source_files(&root.join(crate_name).join("src"), &mut sources)?;
    sources.sort();
    for path in &sources {
        let relative = path.strip_prefix(root).unwrap_or(path);
        feed(&mut hasher, relative.to_string_lossy().as_bytes());
        let bytes =
            std::fs::read(path).map_err(|error| io_failure("a crate source file reads", &error))?;
        feed(&mut hasher, &bytes);
    }
    for name in dependencies {
        let bytes = std::fs::read(rlib_path(root, name))
            .map_err(|error| io_failure(&format!("the {name} rlib reads"), &error))?;
        feed(&mut hasher, name.as_bytes());
        feed(&mut hasher, &bytes);
    }
    let metadata = std::fs::metadata(plugin)
        .map_err(|error| io_failure("the plugin dylib's metadata reads", &error))?;
    feed(&mut hasher, &metadata.len().to_le_bytes());
    let stamp = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0_u128, |elapsed| elapsed.as_nanos());
    feed(&mut hasher, &stamp.to_le_bytes());
    Ok(smelt_cas::Key::from_bytes(*hasher.finalize().as_bytes()))
}

/// Fold one length-prefixed part into the harness digest so two inputs
/// cannot alias across a boundary.
fn feed(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    hasher.update(&len.to_le_bytes());
    hasher.update(bytes);
}

/// Every file under a crate's source tree, recursively.
fn source_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), TestError> {
    let entries =
        std::fs::read_dir(dir).map_err(|error| io_failure("a crate source tree reads", &error))?;
    for entry in entries {
        let entry = entry.map_err(|error| io_failure("a crate source tree reads", &error))?;
        let path = entry.path();
        if path.is_dir() {
            source_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// One real `rustc --test` harness session per crate, plugin loaded (the
/// W26 acceptance's argv shape and handle env): the session aborts with
/// the §2.4.5 fallback diagnostic — expected — and the record it wrote
/// before the abort is the crate's entered sets. A crate whose inputs
/// match a stored session record serves it with no session at all (W106).
fn harness_selections(
    store: &mut FileStore,
    root: &Path,
    plugin: &Path,
    targets: &[HarnessTarget],
) -> Result<BTreeMap<String, SelectionRecord>, TestError> {
    let arena = root.join("target/smelt/arena.cas");
    let fallbacks = root.join("target/smelt/fallbacks.cas");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let mut records = BTreeMap::new();
    let mut misses = Vec::new();
    for target in targets {
        match store.get(&target.key)? {
            Some((_, bytes)) => {
                records.insert(target.crate_name.clone(), SelectionRecord::decode(&bytes)?);
            }
            None => misses.push(target),
        }
    }
    if misses.is_empty() {
        return Ok(records);
    }
    for target in &misses {
        let mut args = target.args.clone();
        args.push(format!("-Zcodegen-backend={}", plugin.display()));
        let status = Command::new(&rustc)
            .args(&args)
            .env("SMELT_CAS", &arena)
            .env("SMELT_FALLBACKS", &fallbacks)
            .current_dir(root)
            .status()
            .map_err(|error| {
                io_failure(
                    &format!("the {} harness session failed to start", target.crate_name),
                    &error,
                )
            })?;
        if status.success() {
            return Err(TestError::Driver(format!(
                "the {} harness session succeeded where the §2.4.5 \
                 fallback abort is the recorded verdict: the plugin did not run",
                target.crate_name
            )));
        }
    }
    // The sessions committed their records under the crate's harness key;
    // copy each under the content key so the next run over the same bytes
    // serves it without a session. The sessions were external processes, so
    // the open store is refreshed before reading their records.
    let mut fresh = crate::run::open_records(root)?;
    for target in &misses {
        // The harness session's record rides the harness domain (the M1
        // warm-verdict fix): its bindings fold the `cfg(test)` items, and
        // the lib record's key is the changed set's current side.
        let Some((_, bytes)) = fresh.get(&harness_selection_key(&target.crate_name))? else {
            return Err(TestError::Store(format!(
                "the {} harness session wrote no selection record: \
                 the postings have no source",
                target.crate_name
            )));
        };
        fresh.insert(target.key, Tag::Selection.pack(false), &bytes)?;
        records.insert(target.crate_name.clone(), SelectionRecord::decode(&bytes)?);
    }
    fresh.commit()?;
    fresh.flush()?;
    *store = fresh;
    Ok(records)
}

/// The `rustc --test` argv a crate's sessions compile with — the W26
/// acceptance's shape: edition, crate name, the out dir, the `-L`
/// dependency path (transitive resolution), and the crate's direct
/// dependencies as `--extern` bindings to the workers' rlibs.
fn harness_args(root: &Path, crate_name: &str, out: &Path, dependencies: &[String]) -> Vec<String> {
    let mut args = vec![
        "--edition=2021".to_owned(),
        "--test".to_owned(),
        "--crate-name".to_owned(),
        crate_name.to_owned(),
        "-Cdebuginfo=0".to_owned(),
        "-Copt-level=0".to_owned(),
        format!("--out-dir={}", out.display()),
        format!("-Ldependency={}", out.display()),
        root.join(crate_name)
            .join("src/lib.rs")
            .display()
            .to_string(),
    ];
    for name in dependencies {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", rlib_path(root, name).display()));
    }
    args
}

/// The §2.4.5 stock re-invocation: one real `rustc --test` session per
/// crate *without* the plugin — the harness binary the fork-server's
/// children exec. The binary rides the crate's content key, so a run over
/// the same inputs serves it with no session (W106).
fn fallback_binaries(
    root: &Path,
    targets: &[HarnessTarget],
) -> Result<BTreeMap<String, PathBuf>, TestError> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let mut binaries = BTreeMap::new();
    for target in targets {
        if !target.binary.is_file() {
            let status = Command::new(&rustc)
                .args(&target.args)
                .current_dir(root)
                .status()
                .map_err(|error| {
                    io_failure(
                        &format!("the {} stock session failed to start", target.crate_name),
                        &error,
                    )
                })?;
            if !status.success() {
                return Err(TestError::Driver(format!(
                    "the {} stock re-invocation failed: the §2.4.5 \
                     fallback could not produce the harness binary",
                    target.crate_name
                )));
            }
        }
        binaries.insert(target.crate_name.clone(), target.binary.clone());
    }
    Ok(binaries)
}

/// The runnable tests: every test the harness binaries list (`--list` is
/// the binary's own authority on its report spellings) whose entered set
/// the harness record carries. Deterministic order: the harness records'
/// crate order, then name order.
fn runnable_tests(
    store: &mut FileStore,
    targets: &[HarnessTarget],
    harness: &BTreeMap<String, SelectionRecord>,
    binaries: &BTreeMap<String, PathBuf>,
) -> Result<Vec<Runnable>, TestError> {
    let mut runnable = Vec::new();
    for (crate_name, record) in harness {
        let Some(binary) = binaries.get(crate_name) else {
            return Err(TestError::Driver(format!(
                "the {crate_name} harness binary is missing after the stock \
                 re-invocation"
            )));
        };
        let content_key = targets
            .iter()
            .find(|target| &target.crate_name == crate_name)
            .map(|target| target.key);
        for name in list_tests_cached(store, crate_name, content_key, binary)? {
            let key = test_key(crate_name, &name);
            let entered = record.entered_of(&key).ok_or_else(|| {
                TestError::Store(format!(
                    "the {crate_name} harness record does not know `{name}`: \
                     the postings and the binary disagree"
                ))
            })?;
            runnable.push(Runnable {
                crate_name: crate_name.clone(),
                test_name: name,
                spec: TestSpec {
                    test: key,
                    entered,
                    outside: Vec::new(),
                },
                binary: binary.clone(),
            });
        }
    }
    Ok(runnable)
}

/// The harness binary's own test inventory: `--list`, one report spelling
/// per line, each entry suffixed `: test` (the inventory's kind marker —
/// the summary line does not carry it). A discovery invocation, not an
/// attempt.
fn list_tests(binary: &Path) -> Result<Vec<String>, TestError> {
    let output = Command::new(binary)
        .arg("--list")
        .output()
        .map_err(|error| io_failure(&format!("{} --list failed", binary.display()), &error))?;
    if !output.status.success() {
        return Err(TestError::Driver(format!(
            "{} --list failed: the binary's own inventory is unreadable",
            binary.display()
        )));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| TestError::Io("the test list is not UTF-8".to_owned()))?;
    let mut names = text
        .lines()
        .map(str::trim)
        .filter_map(|line| line.strip_suffix(": test"))
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    names.sort();
    Ok(names)
}

/// The domain label the cached `--list` inventories live under (W109):
/// the binary's own report spellings, keyed by the crate's harness content
/// key, so an unchanged crate answers from the store with no exec.
const TEST_LIST_LABEL: &str = "smelt test list 1";

/// `--list` on the harness binary, cached under the crate's harness
/// content key: the exec costs a process start per crate on every run and
/// the inventory only moves with the binary.
fn list_tests_cached(
    store: &mut FileStore,
    crate_name: &str,
    content_key: Option<smelt_cas::Key>,
    binary: &Path,
) -> Result<Vec<String>, TestError> {
    let Some(content_key) = content_key else {
        return list_tests(binary);
    };
    let cache_key = smelt_cas::Key::domain(
        TEST_LIST_LABEL,
        &[crate_name.as_bytes(), content_key.as_bytes()],
    );
    if let Some((_, bytes)) = store.get(&cache_key)? {
        let text = String::from_utf8(bytes)
            .map_err(|_| TestError::Io("the stored test list is not UTF-8".to_owned()))?;
        return Ok(text
            .lines()
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect());
    }
    let names = list_tests(binary)?;
    store.insert(
        cache_key,
        Tag::Selection.pack(false),
        names.join("\n").as_bytes(),
    )?;
    Ok(names)
}

/// Execute the rerun set through the fork-server pool: dispatch one
/// attempt per undecided test, collect them as they land, and re-dispatch
/// the hung ones while their retry budget lasts. Returns the executor
/// core's attempt list — one fresh forked child per attempt.
fn execute(options: &TestOptions, rerun: &[&Runnable]) -> Result<Vec<Attempt>, TestError> {
    if rerun.is_empty() {
        return Ok(Vec::new());
    }
    let binary = fork_server_binary()?;
    let pool = ForkServerPool::spawn(&binary, options.servers)
        .map_err(|error| io_failure("the fork-server pool failed to spawn", &error))?;
    let mut pool = pool;

    // Per test: the attempts so far, and whether a verdict decided it.
    let mut observed: Vec<Vec<(u64, Outcome)>> = vec![Vec::new(); rerun.len()];
    let mut pending: Vec<bool> = vec![true; rerun.len()];

    loop {
        let mut slots: Vec<Option<usize>> = vec![None; rerun.len()];
        for (index, test) in rerun.iter().enumerate() {
            if !pending[index] {
                continue;
            }
            let request = AttemptRequest {
                binary: test.binary.clone(),
                test: test.test_name.clone(),
                timeout: options.attempt_timeout,
            };
            let slot = pool
                .dispatch(&request)
                .map_err(|error| io_failure("the fork-server rejected the attempt", &error))?;
            slots[index] = Some(slot);
        }
        if slots.iter().all(Option::is_none) {
            break;
        }
        for (index, slot) in slots.iter().enumerate() {
            let Some(slot) = slot else { continue };
            let report = pool
                .collect(*slot)
                .map_err(|error| io_failure("the fork-server's report failed", &error))?;
            observed[index].push((report.pid, report.outcome));
            match report.outcome {
                Outcome::Pass | Outcome::Fail => pending[index] = false,
                Outcome::Hung => {
                    if observed[index].len()
                        >= usize::try_from(options.attempt_budget).unwrap_or(usize::MAX)
                    {
                        pending[index] = false;
                    }
                }
            }
        }
    }

    let mut attempts = Vec::new();
    for (index, test) in rerun.iter().enumerate() {
        for (pid, outcome) in &observed[index] {
            attempts.push(Attempt::of(test.spec.test, *pid, *outcome));
        }
    }
    Ok(attempts)
}

/// The fork-server binary: this process in production (the `smelt`
/// binary serves its own fork-server mode), the workspace's own binary
/// built on demand in tests and other hosts — the same compile-time
/// discovery rule the driver binary's resolver follows.
fn fork_server_binary() -> Result<PathBuf, TestError> {
    if let Ok(exe) = std::env::current_exe()
        && exe.file_stem().is_some_and(|stem| stem == "smelt")
    {
        return Ok(exe);
    }
    crate::run::build_workspace_member(&["-p", "smelt"]).map_err(|error| {
        TestError::Io(format!("the fork-server binary failed to build: {error}"))
    })?;
    let binary = crate::run::workspace_target().join("smelt");
    if binary.is_file() {
        Ok(binary)
    } else {
        Err(TestError::Io(format!(
            "the fork-server binary is missing after the build: {}",
            binary.display()
        )))
    }
}

/// The workspace's lib dependency edges for `crate_name`, read from the
/// graph by content (§2.1: never run cargo): the direct dependencies'
/// package names, for the harness sessions' `--extern` bindings.
fn direct_dependencies(graph: &Graph, crate_name: &str) -> Vec<String> {
    let units = graph.units();
    let mut names = Vec::new();
    for &index in graph.workspace_units() {
        let unit = &units[index];
        if unit.package == crate_name && unit.kind == TargetKind::Lib {
            for &dep in &unit.deps {
                names.push(units[dep].package.clone());
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The content-based ingest the pool's engine runs (§1.4 step 2), for the
/// dependency edges the harness sessions bind.
fn ingest_graph(root: &Path) -> Result<Graph, TestError> {
    let lock_bytes = std::fs::read(root.join("Cargo.lock"))
        .map_err(|error| io_failure("Cargo.lock is missing", &error))?;
    let lock = Lockfile::parse(&lock_bytes)
        .map_err(|error| TestError::Driver(format!("Cargo.lock failed to ingest: {error}")))?;
    let members = workspace_members(root)?;
    let mut manifests = Vec::new();
    for member in &members {
        let bytes = std::fs::read(root.join(member).join("Cargo.toml"))
            .map_err(|error| io_failure(&format!("{member}/Cargo.toml is missing"), &error))?;
        let manifest = Manifest::parse(&bytes)
            .map_err(|error| TestError::Driver(format!("{member} failed to ingest: {error}")))?;
        manifests.push(manifest);
    }
    Graph::ingest(&lock, &manifests)
        .map_err(|error| TestError::Driver(format!("the unit graph failed to ingest: {error}")))
}

/// The workspace member list, read from the root manifest by content —
/// the pool engine's own discovery.
fn workspace_members(root: &Path) -> Result<Vec<String>, TestError> {
    let bytes = std::fs::read(root.join("Cargo.toml"))
        .map_err(|error| io_failure("the workspace manifest is missing", &error))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| TestError::Io("the workspace manifest is not UTF-8".to_owned()))?;
    let parsed: toml::Table = toml::from_str(&text).map_err(|error| {
        TestError::Io(format!("the workspace manifest failed to parse: {error}"))
    })?;
    let members = parsed
        .get("workspace")
        .and_then(toml::Value::as_table)
        .and_then(|table| table.get("members"))
        .and_then(toml::Value::as_array)
        .ok_or_else(|| TestError::Io("the workspace declares no members".to_owned()))?;
    Ok(members
        .iter()
        .filter_map(toml::Value::as_str)
        .map(ToOwned::to_owned)
        .collect())
}

/// The coordinator's out dir for the dev profile — the same derivation
/// the pool applies, so the harness sessions bind the rlibs the workers
/// produced.
fn out_dir(root: &Path) -> PathBuf {
    root.join("target/smelt/out")
}

/// The harness binaries' own directory (W37): `rustc --test` names the
/// harness binary after the crate, and a bin unit's real executable lives
/// at `out/<crate-name>` — one directory cannot hold both. The harness
/// sessions write into `out-smelt-test/`, so the build's artifact of
/// record and the fork-server's harness binary never overwrite each other.
fn harness_dir(root: &Path) -> Result<PathBuf, TestError> {
    let dir = root.join("target/smelt/out-smelt-test");
    std::fs::create_dir_all(&dir).map_err(|error| io_failure("the harness dir failed", &error))?;
    Ok(dir)
}

/// The rlib path a dependency unit's stock session emitted.
fn rlib_path(root: &Path, name: &str) -> PathBuf {
    out_dir(root).join(format!("lib{name}.rlib"))
}

/// The executor oracle's violation, as the command's error line.
fn violation_line(violation: ExecViolation) -> String {
    match violation {
        ExecViolation::ProcessReuse => {
            "a fork-server process served more than one attempt".to_owned()
        }
        ExecViolation::VerdictDrift => {
            "the same result key was answered with a different verdict".to_owned()
        }
        ExecViolation::Unrecorded => "a spec'd test ended with no verdict".to_owned(),
    }
}

/// The report's inputs: the build lifecycle's answer, the selection's
/// answer, the runnable suite, the fresh and stored verdicts, and the
/// fork-server's own knobs.
struct RenderContext<'a> {
    root: &'a Path,
    report: &'a BuildReport,
    changed: usize,
    total: usize,
    ran: usize,
    runnable: &'a [Runnable],
    /// This run's step-4 records (keyed by test key in the map below).
    fresh: &'a [Record],
    /// The stored verdicts this run served (keyed by result key).
    stored: &'a BTreeMap<smelt_cas::Key, Record>,
    options: &'a TestOptions,
    generation: u64,
    /// The covered crates' image ride lines (the W53 panic seam bound).
    ride: &'a [String],
}

/// The report the command prints: the build lifecycle's answer (the same
/// unit rows the `build` command renders), the §1.4 step-2 selection's
/// answer, one line per test — the rerun set with its fresh verdicts, the
/// stored set with the verdicts its records carry — and the fork-server's
/// own knobs.
fn render(context: &RenderContext<'_>) -> String {
    let verdicts: BTreeMap<smelt_cas::Key, (Verdict, u32)> = context
        .fresh
        .iter()
        .map(|record| (record.test, (record.verdict, record.attempts)))
        .collect();
    let mut text = String::new();
    let _ = writeln!(text, "smelt test {}", context.root.display());
    let _ = writeln!(text, "units:  {}", context.report.units.len());
    for unit in &context.report.units {
        let _ = writeln!(text, "{}", crate::build::unit_line(unit));
    }
    let _ = writeln!(text, "changed code identities: {}", context.changed);
    let _ = writeln!(
        text,
        "selection: {} of {} tests ({} stored)",
        context.ran,
        context.total,
        context.total - context.ran,
    );
    for test in context.runnable {
        if let Some((verdict, attempts)) = verdicts.get(&test.spec.test) {
            let _ = writeln!(
                text,
                "  {}::{} ran: {} ({} {})",
                test.crate_name,
                test.test_name,
                verdict_word(*verdict),
                attempts,
                if *attempts == 1 {
                    "attempt"
                } else {
                    "attempts"
                },
            );
        } else {
            let key = result_key(test.spec.test, &test.spec.entered, &test.spec.outside);
            let word = context
                .stored
                .get(&key)
                .map_or("unanswered", |record| verdict_word(record.verdict));
            let _ = writeln!(
                text,
                "  {}::{} stored: {}",
                test.crate_name, test.test_name, word,
            );
        }
    }
    let _ = writeln!(
        text,
        "fork-servers: {} resident (one fork per attempt, budget {}, timeout {} ms)",
        context.options.servers,
        context.options.attempt_budget,
        context.options.attempt_timeout.as_millis(),
    );
    for line in context.ride {
        let _ = writeln!(text, "{line}");
    }
    let _ = writeln!(text, "generation {} committed", context.generation);
    text
}

/// The verdict's report word.
fn verdict_word(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Pass => "pass",
        Verdict::Fail => "fail",
        Verdict::Timeout => "timeout",
    }
}
