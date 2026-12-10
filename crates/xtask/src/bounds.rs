//! The §4.3 bounds harness: run the cas benches, record their verdicts
//! with the INV-12 tuple, and rule on the launch claim.
//!
//! §4.3 of `docs/ARCHITECTURE.md`:
//!
//! > "Every recorded number carries `(commit, runner class, corpus,
//! >  command)` — INV-12. … Harness: `cargo run -p xtask -- bounds
//! >  [--check] [--corpus <name>]` writes `perf/bounds.json` with the
//! >  INV-12 tuple per row. `--check` exits nonzero when any enforced
//! >  budget exceeds target × 1.10."
//!
//! §5 order W02 landed the harness skeleton: it enumerates the cas
//! benches (`crates/smelt-cas/benches/`), runs each through the real
//! `cargo bench` edge, and records the verdicts into `perf/bounds.json`
//! with the INV-12 tuple per row and every §4.1 target labeled with its
//! basis. The benches carry their own §4.1 budget assertions (each prints
//! its budget against its measurement and asserts the honest drive is
//! clean), so a failed bench row *is* an enforced budget breach past its
//! target — the `--check` rule W02 can already enforce. The decision core
//! stays the cas oracle: [`drive_bounds`] and its planted control are
//! re-pinned by the W02 tests.
//!
//! §5 order W31 lands the launch half this file's earlier revision named:
//! the measured µs rows are wired into the same report —
//! [`probe_no_op`] times the real §2.1 no-op seam per the §4.3 protocol
//! (3 warmups discarded, 20 measured reps, p50 and p99) and
//! [`measurement_rows`] judges every §4.1 row by the blaze rule — and
//! [`launch_section`] carries the §4.3 runner-class launch verdict
//! ([`drive_launch_gate`]: a DEV-SANDBOX run is recorded,
//! `pending-ref-mac`, never green) plus the [`launch_checklist`] that
//! walks W31's deliverable clauses on the real filesystem.
//!
//! [`drive_bounds`]: smelt_cas::drive_bounds
//! [`drive_launch_gate`]: smelt_cas::drive_launch_gate

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use smelt_cas::{
    BLAZE_TOLERANCE_PCT, BoundsReport, Certificate, Key, Measurement, MemoryStore, Metric,
    RunnerClass, Store, Tag, Watcher, bounds_fixture, drive_bounds, drive_launch_gate, no_op,
    planted_over_budget,
};

/// The runner class this sandbox produces (§4.3: "Sandbox-class runners
/// may produce *development* numbers"; launch gates require `REF-MAC`).
pub const DEV_RUNNER_CLASS: &str = "DEV-SANDBOX";

/// The report generator label; versioned like the plan's wire formats.
pub const REPORT_GENERATOR: &str = "xtask bounds 1";

/// Where a workspace report lands (§4.3: `perf/bounds.json`).
pub const PERF_JSON: &str = "perf/bounds.json";

/// How a bench row came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowStatus {
    /// The bench ran clean — its §4.1 budget assertions held.
    Pass,
    /// The bench failed; the string carries the diagnostic tail.
    Fail(String),
}

impl RowStatus {
    /// The row's stable JSON label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail(_) => "fail",
        }
    }

    /// The failure diagnostic, if the row failed.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Pass => None,
            Self::Fail(reason) => Some(reason.as_str()),
        }
    }
}

/// The INV-12 context every recorded number carries: "every recorded
/// number carries commit, runner class, corpus, command; targets labeled".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerContext {
    /// The commit the run measured (`git rev-parse HEAD`); `"unknown"`
    /// when the root is not a git tree — recorded, never invented.
    pub commit: String,
    /// The runner class (§4.3 hardware classes; a sandbox records
    /// `DEV-SANDBOX`).
    pub runner_class: &'static str,
    /// The corpus the rows measured against (§4.3 corpora).
    pub corpus: String,
}

impl RunnerContext {
    /// Detect the context of this run: the commit through the real `git`
    /// edge, asked in `root` (the workspace tree the harness measures),
    /// and the sandbox's honest runner class.
    #[must_use]
    pub fn detect(root: &Path) -> Self {
        let commit = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(root)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|commit| !commit.is_empty())
            .unwrap_or_else(|| "unknown".to_owned());
        Self {
            commit,
            runner_class: DEV_RUNNER_CLASS,
            corpus: "CORPUS-2".to_owned(),
        }
    }
}

/// One recorded bench run: the INV-12 command it ran and how it landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchRow {
    /// The bench name (the `benches/<name>.rs` stem).
    pub bench: String,
    /// The exact command the harness ran (INV-12).
    pub command: String,
    /// The bench's own verdict — its internal §4.1 budget assertions.
    pub status: RowStatus,
    /// The bench's wall-clock duration, in microseconds. This is the cost
    /// of the run itself, recorded for context — not a §4.1 metric
    /// measurement.
    pub duration_us: u64,
}

/// One §4.1 target row: the labeled budget the gate enforces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BudgetRow {
    /// The §4.1 row label.
    pub metric: &'static str,
    /// The §4.1 target, in microseconds (labeled `derived` — the plan's
    /// own basis for the µs rows).
    pub budget_us: u64,
    /// The §4.2 hard gate, when the launch gate names one.
    pub hard_gate_us: Option<u64>,
    /// The blaze-rule tolerance percent (§4.2: "within 10%").
    pub tolerance_pct: u64,
    /// The §4.1 basis label, carried verbatim (INV-12: targets labeled).
    pub basis: &'static str,
}

/// Every §4.1 µs-bound target, in table order, with its labeled basis.
#[must_use]
pub fn budget_rows() -> Vec<BudgetRow> {
    Metric::ALL
        .iter()
        .map(|&metric| BudgetRow {
            metric: metric.label(),
            budget_us: metric.budget_us(),
            hard_gate_us: metric.hard_gate_us(),
            tolerance_pct: BLAZE_TOLERANCE_PCT,
            basis: "derived",
        })
        .collect()
}

/// The cas bench set: every `benches/<name>.rs` under `bench_dir`, sorted,
/// suffixes stripped — a pure function of the directory contents.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the directory cannot be listed, with
/// the path named.
pub fn cas_bench_names(bench_dir: &Path) -> Result<Vec<String>, BoundsError> {
    let entries = fs::read_dir(bench_dir)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", bench_dir.display())))?;
    let mut names = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| BoundsError::Io(format!("the bench list walked: {error}")))?
            .path();
        if path.extension().is_some_and(|ext| ext == "rs")
            && let Some(stem) = path.file_stem()
        {
            names.push(stem.to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// Run the named benches through the real `cargo bench` edge — one spawn
/// per bench, in the workspace root — and record their rows. The harness
/// runs the real seam, never a mirror (INV-07).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when a bench cannot be spawned, with the
/// command named.
pub fn run_benches(workspace_root: &Path, names: &[String]) -> Result<Vec<BenchRow>, BoundsError> {
    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let command = format!("cargo bench -p smelt-cas --bench {name}");
        let started = Instant::now();
        let output = Command::new("cargo")
            .args(["bench", "-p", "smelt-cas", "--bench", name])
            .current_dir(workspace_root)
            .output()
            .map_err(|error| BoundsError::Io(format!("{command}: {error}")))?;
        let duration_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let status = if output.status.success() {
            RowStatus::Pass
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail = stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
            RowStatus::Fail(tail)
        };
        rows.push(BenchRow {
            bench: name.clone(),
            command,
            status,
            duration_us,
        });
    }
    Ok(rows)
}

/// The `--check` verdict: `0` when every row passed, `1` when any enforced
/// budget breached. Each cas bench asserts its own §4.1 budgets under the
/// blaze rule, so a failed row is a budget past its target — the §4.3
/// `--check` rule W02 can already enforce end to end.
#[must_use]
pub fn check_rows(rows: &[BenchRow]) -> i32 {
    i32::from(
        rows.iter()
            .any(|row| matches!(row.status, RowStatus::Fail(_))),
    )
}

/// The §4.2 oracle's own proof of teeth, recorded beside the bench rows:
/// the honest at-budget fixture is clean, and the planted 25% overrun
/// trips both the blaze-rule tolerance and the §4.2 hard gate.
#[must_use]
pub fn oracle_reports() -> (BoundsReport, BoundsReport) {
    (bounds_fixture(), planted_over_budget())
}

/// The §4.1 row state the report records: the §4.3 µs measurement wired
/// beside its §4.1 bound, judged by the blaze rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeasurementRow {
    /// The §4.1 row label.
    pub metric: &'static str,
    /// The measured p50, in microseconds (`None` when the row has no
    /// reading on this runner — recorded unmeasured, never silently
    /// passed).
    pub measured_us: Option<u64>,
    /// The measured p99, in microseconds (§4.3: "report p50 and p99");
    /// `None` without a reading.
    pub p99_us: Option<u64>,
    /// The §4.1 bound, in microseconds.
    pub budget_us: u64,
    /// The blaze-rule limit (bound + 10%), in microseconds.
    pub limit_us: u64,
    /// The §4.2 hard gate, when the launch gate names one.
    pub hard_gate_us: Option<u64>,
    /// The row's verdict: `"within"`, `"over"` (past the blaze limit),
    /// `"gate"` (past a §4.2 hard gate), or `"unmeasured"`.
    pub status: &'static str,
}

/// Judge every §4.1 row by the blaze rule, in §4.1 table order: the
/// latest reading per metric wins (the harness checks the latest sample,
/// never the fastest — the cas oracle's own rule), a reading past a §4.2
/// hard gate is `"gate"`, one past the blaze limit `"over"`, and a row
/// with no reading stays honestly `"unmeasured"`.
#[must_use]
pub fn measurement_rows(measurements: &[Measurement]) -> Vec<MeasurementRow> {
    Metric::ALL
        .iter()
        .map(|&metric| {
            let latest = measurements
                .iter()
                .rev()
                .find(|m| m.metric == metric)
                .map(|m| m.measured_us);
            let status = match latest {
                None => "unmeasured",
                Some(measured_us)
                    if metric.hard_gate_us().is_some_and(|gate| measured_us > gate) =>
                {
                    "gate"
                }
                Some(measured_us) if measured_us > metric.limit_us() => "over",
                Some(_) => "within",
            };
            MeasurementRow {
                metric: metric.label(),
                measured_us: latest,
                p99_us: None,
                budget_us: metric.budget_us(),
                limit_us: metric.limit_us(),
                hard_gate_us: metric.hard_gate_us(),
                status,
            }
        })
        .collect()
}

/// The no-op probe's reading: the §4.3 protocol's summary over the real
/// §2.1 no-op seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeReading {
    /// The p50 per-call cost, in microseconds.
    pub p50_us: u64,
    /// The p99 per-call cost, in microseconds.
    pub p99_us: u64,
    /// The measured reps (§4.3: 20).
    pub reps: usize,
    /// The warmup runs discarded before them (§4.3: 3).
    pub warmups_discarded: usize,
}

/// How many `no_op` calls one probe rep times. The seam's per-call cost is
/// sub-µs, so a rep batches [`PROBE_CALLS`] calls and divides — the same
/// convention the cas bounds bench uses.
pub const PROBE_CALLS: usize = 10_000;

/// The §4.3 protocol's rep count: "3 warmup runs discarded; 20 measured
/// reps; report p50 and p99".
pub const PROBE_REPS: usize = 20;

/// Time the real §2.1 no-op seam — a live watcher, a committed
/// certificate, one generation compare plus one CAS probe per call — and
/// report the p50/p99 per-call cost. The nearest-rank percentiles over the
/// 20 measured reps; the plan's §4.2 gate on this row is 500 µs.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the watcher, store, or a probe call
/// fails, with the context named.
pub fn probe_no_op() -> Result<ProbeReading, BoundsError> {
    let dir = std::env::temp_dir().join(format!("smelt-xtask-bounds-probe-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", dir.display())))?;
    let outcome = probe_no_op_in(&dir);
    let _ = fs::remove_dir_all(&dir);
    outcome
}

/// The probe's body, pointed at a scratch directory so [`probe_no_op`] can
/// clean up and tests can pass their own.
fn probe_no_op_in(dir: &Path) -> Result<ProbeReading, BoundsError> {
    let hot = dir.join("lib.rs");
    fs::write(&hot, b"fn a() {}\n")
        .map_err(|error| BoundsError::Io(format!("{}: {error}", hot.display())))?;
    let mut watcher =
        Watcher::new().map_err(|error| BoundsError::Io(format!("watcher: {error}")))?;
    watcher
        .add(&hot)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", hot.display())))?;
    let cert = Certificate::new(
        watcher.generation(),
        Key::domain("smelt xtask bounds probe", &[b"rl"]),
    );
    let cert_key = cert.key();
    let mut store = MemoryStore::new();
    store
        .insert(cert_key, Tag::Certificate.pack(false), &cert.encode())
        .map_err(|error| BoundsError::Io(format!("store insert: {error}")))?;
    store
        .commit()
        .map_err(|error| BoundsError::Io(format!("store commit: {error}")))?;

    let mut rep_us = Vec::with_capacity(PROBE_REPS);
    let mut hits = 0_usize;
    for rep in 0..(3 + PROBE_REPS) {
        let measured = rep >= 3;
        let started = Instant::now();
        for _ in 0..PROBE_CALLS {
            match no_op(&watcher, &store, &cert_key) {
                Ok(true) => hits += 1,
                Ok(false) => {
                    return Err(BoundsError::Io(
                        "the probe left the no-op path (generation mismatch)".to_owned(),
                    ));
                }
                Err(error) => return Err(BoundsError::Io(format!("no_op: {error}"))),
            }
        }
        if measured {
            let nanos = started.elapsed().as_nanos();
            let per_call_us = nanos / u128::try_from(PROBE_CALLS).unwrap_or(1) / 1000;
            rep_us.push(u64::try_from(per_call_us).unwrap_or(0).max(1));
        }
    }
    let total_calls = (3 + PROBE_REPS) * PROBE_CALLS;
    if hits != total_calls {
        return Err(BoundsError::Io(format!(
            "only {hits} of {total_calls} probes hit the no-op path"
        )));
    }
    rep_us.sort_unstable();
    let p50 = rep_us
        .get(rep_us.len() / 2)
        .copied()
        .ok_or_else(|| BoundsError::Io("no probe reps measured".to_owned()))?;
    let p99 = rep_us.last().copied().unwrap_or(p50);
    Ok(ProbeReading {
        p50_us: p50,
        p99_us: p99,
        reps: PROBE_REPS,
        warmups_discarded: 3,
    })
}

/// One launch-checklist row: a W31 deliverable clause and its state on
/// this runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChecklistRow {
    /// The deliverable clause.
    pub name: &'static str,
    /// How the clause stands.
    pub state: ChecklistState,
}

/// How a checklist clause stands: closed, waiting on the reference class,
/// or honestly not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChecklistState {
    /// The clause holds on this runner.
    Ready,
    /// The clause is recorded but its claim needs `REF-MAC` (§4.3).
    Pending(&'static str),
    /// The clause did not run here; the reason says what is missing.
    NotRun(&'static str),
}

impl ChecklistState {
    /// The stable report token.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Pending(_) => "pending",
            Self::NotRun(_) => "not-run",
        }
    }

    /// The clause's reason, when it is not closed.
    #[must_use]
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::Pending(reason) | Self::NotRun(reason) => Some(reason),
        }
    }
}

/// The command demos the plan's README names for the seven real commands
/// (§1.1: build run test watch why du gc) — the demo surface `smelt` ships.
const COMMAND_DEMOS: [&str; 6] = [
    "crates/smelt/examples/du_command_demo.rs",
    "crates/smelt/examples/run_demo.rs",
    "crates/smelt/examples/release_export_demo.rs",
    "crates/smelt/examples/gc_command_demo.rs",
    "crates/smelt/examples/test_command_demo.rs",
    "crates/smelt/examples/watch_demo.rs",
];

/// Walk W31's deliverable clauses (§5: "every §4.1 row measured …; forge
/// baseline re-measured (D-09); README/demo/release workflow complete;
/// `perf/bounds.json` published") as checklist rows over the real
/// filesystem in `root`, the bench verdict, and the probe's presence.
///
/// Two clauses cannot close on this runner, whatever it measures: the
/// §4.3 `REF-MAC`-gated bound rows and the D-09 forge baseline (an
/// external engine the harness does not install). The checklist is never
/// complete on a development-class runner — that honesty is the point.
#[must_use]
pub fn launch_checklist(
    root: &Path,
    benches_green: bool,
    probe_measured: bool,
) -> Vec<ChecklistRow> {
    let workflow_present = root.join(".github/workflows/release.yml").is_file();
    let mut missing_demo = None;
    for demo in COMMAND_DEMOS {
        if !root.join(demo).is_file() {
            missing_demo = Some(demo);
            break;
        }
    }
    vec![
        ChecklistRow {
            name: "cas benches green",
            state: if benches_green {
                ChecklistState::Ready
            } else {
                ChecklistState::NotRun("a bench row failed its §4.1 budget")
            },
        },
        ChecklistRow {
            name: "µs rows measured on this runner",
            state: if probe_measured {
                ChecklistState::Ready
            } else {
                ChecklistState::NotRun("no no-op probe reading")
            },
        },
        ChecklistRow {
            name: "release workflow present",
            state: if workflow_present {
                ChecklistState::Ready
            } else {
                ChecklistState::NotRun("missing .github/workflows/release.yml")
            },
        },
        ChecklistRow {
            name: "command demos present",
            state: match missing_demo {
                None => ChecklistState::Ready,
                Some(demo) => ChecklistState::NotRun(demo),
            },
        },
        ChecklistRow {
            name: "REF-MAC bound rows",
            state: ChecklistState::Pending(
                "§4.3: the launch gate (G6) requires REF-MAC; the rows are recorded here",
            ),
        },
        ChecklistRow {
            name: "forge baseline (D-09)",
            state: ChecklistState::NotRun(
                "forge is an external engine; the D-09 re-measure needs it pinned",
            ),
        },
    ]
}

/// Whether every checklist clause closed. A development-class runner's
/// honest checklist never passes — the `REF-MAC` clause stays pending and
/// the forge baseline stays not-run — so the launch claim cannot be
/// laundered through the checklist.
#[must_use]
pub fn checklist_complete(rows: &[ChecklistRow]) -> bool {
    rows.iter()
        .all(|row| matches!(row.state, ChecklistState::Ready))
}

/// The planted-bug control for the checklist: the all-Ready list a
/// state-blind checker would emit — the plan's rows, with the forge
/// baseline that never ran and the `REF-MAC` rows that cannot close
/// forged closed. [`checklist_complete`] must tell this forged list from
/// the honest [`launch_checklist`] output.
#[must_use]
pub fn planted_ready_checklist() -> Vec<ChecklistRow> {
    [
        "cas benches green",
        "µs rows measured on this runner",
        "release workflow present",
        "command demos present",
        "REF-MAC bound rows",
        "forge baseline (D-09)",
    ]
    .iter()
    .map(|&name| ChecklistRow {
        name,
        state: ChecklistState::Ready,
    })
    .collect()
}

/// The report's launch half: the runner class the numbers were recorded
/// on, the §4.3 launch verdict, the measured µs rows, and the W31
/// checklist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSection {
    /// The §4.3 hardware class label (INV-12).
    pub runner_class: &'static str,
    /// The launch verdict label (`green` | `pending-ref-mac` | `breached`).
    pub verdict: &'static str,
    /// The measured §4.1 rows, judged by the blaze rule.
    pub measurements: Vec<MeasurementRow>,
    /// The W31 deliverable checklist.
    pub checklist: Vec<ChecklistRow>,
}

/// Build the launch section for this run: the probe's reading becomes the
/// no-op row (p50 judged by the blaze rule, p99 recorded), every other
/// §4.1 row stays honestly unmeasured on this class, and the verdict is
/// the class-gated [`drive_launch_gate`] ruling — `DEV-SANDBOX` never
/// claims green.
#[must_use]
pub fn launch_section(
    root: &Path,
    probe: Option<&ProbeReading>,
    benches_green: bool,
) -> LaunchSection {
    let readings: Vec<Measurement> = probe
        .map(|reading| Measurement {
            metric: Metric::NoOpRebuild,
            measured_us: reading.p50_us,
        })
        .into_iter()
        .collect();
    let mut measurements = measurement_rows(&readings);
    if let (Some(row), Some(reading)) = (
        measurements
            .iter_mut()
            .find(|row| row.metric == Metric::NoOpRebuild.label()),
        probe,
    ) {
        row.p99_us = Some(reading.p99_us);
    }
    let report = drive_bounds(&readings);
    let gate = drive_launch_gate(RunnerClass::DevSandbox, &report);
    LaunchSection {
        runner_class: RunnerClass::DevSandbox.label(),
        verdict: gate.verdict.label(),
        measurements,
        checklist: launch_checklist(root, benches_green, probe.is_some()),
    }
}

/// Render the report: deterministic JSON — rows in the order recorded,
/// budgets in §4.1 order, the launch half (measured µs rows, class-gated
/// verdict, checklist) in launch-section order, and the INV-12 tuple in
/// the header and every row's command. Two identical runs render
/// byte-identical text (INV-03).
#[must_use]
pub fn report_json(
    context: &RunnerContext,
    rows: &[BenchRow],
    budgets: &[BudgetRow],
    launch: &LaunchSection,
) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "{{");
    let _ = writeln!(text, "  \"generator\": \"{}\",", escape(REPORT_GENERATOR));
    let _ = writeln!(text, "  \"commit\": \"{}\",", escape(&context.commit));
    let _ = writeln!(
        text,
        "  \"runner_class\": \"{}\",",
        escape(context.runner_class)
    );
    let _ = writeln!(text, "  \"corpus\": \"{}\",", escape(&context.corpus));
    let _ = writeln!(text, "  \"rows\": [");
    for (index, row) in rows.iter().enumerate() {
        let comma = if index + 1 == rows.len() { "" } else { "," };
        let _ = writeln!(
            text,
            "    {{\"bench\": \"{}\", \"command\": \"{}\", \"status\": \"{}\", \"duration_us\": {}, \"reason\": {}}}{comma}",
            escape(&row.bench),
            escape(&row.command),
            row.status.label(),
            row.duration_us,
            match row.status.reason() {
                Some(reason) => format!("\"{}\"", escape(reason)),
                None => "null".to_owned(),
            }
        );
    }
    let _ = writeln!(text, "  ],");
    let _ = writeln!(text, "  \"budgets\": [");
    for (index, budget) in budgets.iter().enumerate() {
        let comma = if index + 1 == budgets.len() { "" } else { "," };
        let gate = budget
            .hard_gate_us
            .map_or_else(|| "null".to_owned(), |us| us.to_string());
        let _ = writeln!(
            text,
            "    {{\"metric\": \"{}\", \"budget_us\": {}, \"hard_gate_us\": {}, \"tolerance_pct\": {}, \"basis\": \"{}\"}}{comma}",
            escape(budget.metric),
            budget.budget_us,
            gate,
            budget.tolerance_pct,
            escape(budget.basis)
        );
    }
    let _ = writeln!(text, "  ],");
    let _ = writeln!(text, "  \"measurements\": [");
    for (index, row) in launch.measurements.iter().enumerate() {
        let comma = if index + 1 == launch.measurements.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(
            text,
            "    {{\"metric\": \"{}\", \"measured_us\": {}, \"p99_us\": {}, \"budget_us\": {}, \"limit_us\": {}, \"hard_gate_us\": {}, \"status\": \"{}\"}}{comma}",
            escape(row.metric),
            number_or_null(row.measured_us),
            number_or_null(row.p99_us),
            row.budget_us,
            row.limit_us,
            number_or_null(row.hard_gate_us),
            escape(row.status),
        );
    }
    let _ = writeln!(text, "  ],");
    let _ = writeln!(
        text,
        "  \"launch\": {{\"runner_class\": \"{}\", \"verdict\": \"{}\"}},",
        escape(launch.runner_class),
        escape(launch.verdict)
    );
    let _ = writeln!(text, "  \"checklist\": [");
    for (index, row) in launch.checklist.iter().enumerate() {
        let comma = if index + 1 == launch.checklist.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(
            text,
            "    {{\"name\": \"{}\", \"state\": \"{}\", \"reason\": {}}}{comma}",
            escape(row.name),
            escape(row.state.label()),
            match row.state.reason() {
                Some(reason) => format!("\"{}\"", escape(reason)),
                None => "null".to_owned(),
            }
        );
    }
    let _ = writeln!(text, "  ]");
    let _ = writeln!(text, "}}");
    text
}

/// An optional number as the JSON reports it: digits or `null`.
fn number_or_null(value: Option<u64>) -> String {
    value.map_or_else(|| "null".to_owned(), |us| us.to_string())
}

/// Write the report into `perf_dir` as `bounds.json` (the directory is
/// created as needed; a workspace run passes `<root>/perf`, per §4.3's
/// `perf/bounds.json`) and return the file's path.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the directory or the report cannot be
/// written, with the path named.
pub fn write_report(
    perf_dir: &Path,
    context: &RunnerContext,
    rows: &[BenchRow],
    budgets: &[BudgetRow],
    launch: &LaunchSection,
) -> Result<PathBuf, BoundsError> {
    fs::create_dir_all(perf_dir)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", perf_dir.display())))?;
    let path = perf_dir.join("bounds.json");
    fs::write(&path, report_json(context, rows, budgets, launch))
        .map_err(|error| BoundsError::Io(format!("{}: {error}", path.display())))?;
    Ok(path)
}

/// How the harness itself can fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundsError {
    /// A filesystem or process failure; the string names the context.
    Io(String),
}

impl std::fmt::Display for BoundsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "bounds harness failed: {message}"),
        }
    }
}

impl std::error::Error for BoundsError {}

/// The JSON string escaping the report needs: quotes, backslashes, and
/// control bytes never break the record.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", control as u32);
            }
            other => out.push(other),
        }
    }
    out
}
