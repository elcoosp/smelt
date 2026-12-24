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
    BLAZE_TOLERANCE_PCT, BoundsReport, Certificate, FileStore, Key, Measurement, MemoryStore,
    Metric, Profile, RunnerClass, Store, Tag, Watcher, bounds_fixture, crate_identity_key,
    crate_ingot_index_key, crate_ingot_write_count_key, drive_bounds, drive_launch_gate,
    metadata_serve_count_key, mixed_emit_count_key, no_op, planted_over_budget,
    plugin_fallback_count_key, plugin_fallback_key, selection_key,
};
use smelt_driver::{
    BuildReport, BuildRequest, BuildSession, PollLatencyRow, poll_latency_row, run_build,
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
/// filesystem in `root`, the bench verdict, the probe's presence, and the
/// corpus-tier probe's readings.
///
/// Several clauses cannot close on this runner, whatever it measures: the
/// §4.3 `REF-MAC`-gated bound rows, the D-09 forge baseline (an external
/// engine the harness does not install), and the corpus-tier rows when no
/// corpus probe ran. The checklist is never complete on a
/// development-class runner — that honesty is the point.
#[must_use]
pub fn launch_checklist(
    root: &Path,
    benches_green: bool,
    probe_measured: bool,
    corpus: &CorpusProbe,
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
        ChecklistRow {
            name: "warm-edit row (corpus tier)",
            state: if corpus.warm_edit.is_some() {
                ChecklistState::Ready
            } else if corpus.corpus_notes.is_empty() {
                ChecklistState::NotRun("no corpus-tier warm-edit reading on this run")
            } else {
                ChecklistState::NotRun(
                    "the warm cycle reran past the edited unit (see corpus_notes)",
                )
            },
        },
        ChecklistRow {
            name: "cascade row (corpus tier)",
            state: if corpus.cascade.is_some() {
                ChecklistState::Ready
            } else {
                ChecklistState::NotRun("no corpus-tier cascade reading on this run")
            },
        },
        ChecklistRow {
            name: "CORPUS-RG materialized",
            state: if corpus
                .corpora
                .iter()
                .any(|status| status.name == RG_CORPUS_NAME && !status.commit.is_empty())
            {
                ChecklistState::Ready
            } else {
                ChecklistState::NotRun("`xtask corpus rg` has not been run on this runner")
            },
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
        "warm-edit row (corpus tier)",
        "cascade row (corpus tier)",
        "CORPUS-RG materialized",
    ]
    .iter()
    .map(|&name| ChecklistRow {
        name,
        state: ChecklistState::Ready,
    })
    .collect()
}

/// The report's launch half: the runner class the numbers were recorded
/// on, the §4.3 launch verdict, the measured µs rows, the W31 checklist,
/// and the §4.3 corpora the run recorded (materialized corpora carry their
/// pin commit, tree key, and the honest warm-edit ruling).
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
    /// The §4.3 corpora this run recorded (a materialized CORPUS-RG, and
    /// any corpus-tier ruling the run carries).
    pub corpora: Vec<CorpusStatus>,
    /// The corpus probe's honest refusals (a warm cycle that reran past
    /// the edited unit names its reran set — never a number).
    pub corpus_notes: Vec<String>,
    /// The §4.1 corpus rows this run recorded, in row order: the stock
    /// warm-edit reading, the plugin-path reading, the cascade reading —
    /// each carrying the §4.3 protocol fields, the INV-04 granularity,
    /// and the INV-12 command (the report's per-variant rows).
    pub corpus_rows: Vec<CorpusReading>,
}

/// Build the launch section for a run that carries corpus-tier readings:
/// the probe's reading becomes the no-op row, the corpus probe's reading
/// fills the warm-edit row (p50 judged by the blaze rule, p99 recorded),
/// every other §4.1 row stays honestly unmeasured on this class, the
/// checklist gains the corpus-tier clauses, and the verdict is the
/// class-gated [`drive_launch_gate`] ruling — `DEV-SANDBOX` never claims
/// green.
#[must_use]
pub fn launch_section_with_corpus(
    root: &Path,
    probe: Option<&ProbeReading>,
    corpus: &CorpusProbe,
    benches_green: bool,
) -> LaunchSection {
    let mut readings: Vec<Measurement> = probe
        .map(|reading| Measurement {
            metric: Metric::NoOpRebuild,
            measured_us: reading.p50_us,
        })
        .into_iter()
        .collect();
    if let Some(reading) = corpus.warm_edit.as_ref() {
        readings.push(Measurement {
            metric: Metric::WarmEdit,
            measured_us: reading.p50_us,
        });
    }
    if let Some(reading) = corpus.cascade.as_ref() {
        readings.push(Measurement {
            metric: Metric::Cascade50,
            measured_us: reading.p50_us,
        });
    }
    if let Some(reading) = corpus.warm_edit_plugin.as_ref() {
        readings.push(Measurement {
            metric: Metric::WarmEditPath,
            measured_us: reading.p50_us,
        });
    }
    let mut measurements = measurement_rows(&readings);
    if let (Some(row), Some(reading)) = (
        measurements
            .iter_mut()
            .find(|row| row.metric == Metric::NoOpRebuild.label()),
        probe,
    ) {
        row.p99_us = Some(reading.p99_us);
    }
    if let (Some(row), Some(reading)) = (
        measurements
            .iter_mut()
            .find(|row| row.metric == Metric::WarmEdit.label()),
        corpus.warm_edit.as_ref(),
    ) {
        row.p99_us = Some(reading.p99_us);
    }
    if let (Some(row), Some(reading)) = (
        measurements
            .iter_mut()
            .find(|row| row.metric == Metric::Cascade50.label()),
        corpus.cascade.as_ref(),
    ) {
        row.p99_us = Some(reading.p99_us);
    }
    if let (Some(row), Some(reading)) = (
        measurements
            .iter_mut()
            .find(|row| row.metric == Metric::WarmEditPath.label()),
        corpus.warm_edit_plugin.as_ref(),
    ) {
        row.p99_us = Some(reading.p99_us);
    }
    let report = drive_bounds(&readings);
    let gate = drive_launch_gate(RunnerClass::DevSandbox, &report);
    let mut notes = corpus.corpus_notes.clone();
    if let Some(reading) = corpus.cascade.as_ref() {
        notes.push(format!(
            "cascade: {}/{} units rebuilt per cycle ({} reps)",
            reading.units_rebuilt, reading.units_total, reading.reps
        ));
    }
    if let Some(reading) = corpus.warm_edit_plugin.as_ref() {
        notes.push(format!(
            "warm-edit [plugin]: {}/{} units rebuilt per cycle ({} reps) — {}",
            reading.units_rebuilt,
            reading.units_total,
            reading.reps,
            reading
                .evidence
                .as_deref()
                .unwrap_or("no plugin-run evidence recorded")
        ));
    }
    LaunchSection {
        runner_class: RunnerClass::DevSandbox.label(),
        verdict: gate.verdict.label(),
        checklist: launch_checklist(root, benches_green, probe.is_some(), corpus),
        measurements,
        corpora: corpus.corpora.clone(),
        corpus_notes: notes,
        corpus_rows: {
            let mut rows = Vec::new();
            if let Some(reading) = corpus.warm_edit.as_ref() {
                rows.push(reading.clone());
            }
            if let Some(reading) = corpus.warm_edit_plugin.as_ref() {
                rows.push(reading.clone());
            }
            if let Some(reading) = corpus.cascade.as_ref() {
                rows.push(reading.clone());
            }
            rows
        },
    }
}

/// Build the launch section for a run without corpus-tier readings: every
/// corpus clause stays honestly not-run and the warm-edit row unmeasured.
#[must_use]
pub fn launch_section(
    root: &Path,
    probe: Option<&ProbeReading>,
    benches_green: bool,
) -> LaunchSection {
    launch_section_with_corpus(root, probe, &CorpusProbe::default(), benches_green)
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
    push_launch_json(&mut text, launch);
    let _ = writeln!(text, "}}");
    text
}

/// The launch half of the report: the measured µs rows, the class-gated
/// verdict, the W31 checklist, the recorded corpora, and the corpus
/// probe's refusals — one helper so the renderer stays under its lint
/// line budget and each section reads in order.
/// The §4.1 corpus rows' JSON (§5 W39's S1/S2): one row per recorded
/// reading — the stock and plugin-path warm-edit readings and the cascade
/// reading — each with the §4.3 protocol fields, the INV-04 granularity,
/// the plugin-run evidence (null on the stock path), and the INV-12
/// command.
fn push_corpus_rows_json(text: &mut String, corpus_rows: &[CorpusReading]) {
    let _ = writeln!(text, "  \"corpus_rows\": [");
    for (index, reading) in corpus_rows.iter().enumerate() {
        let comma = if index + 1 == corpus_rows.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(
            text,
            "    {{\"corpus\": \"{}\", \"variant\": \"{}\", \"p50_us\": {}, \"p99_us\": {}, \
             \"reps\": {}, \"warmups_discarded\": {}, \"units_rebuilt\": {}, \"units_total\": \
             {}, \"warmup_anomalies\": {}, \"evidence\": {}, \"command\": \"{}\", {}}}{comma}",
            escape(&reading.corpus),
            escape(reading.variant),
            reading.p50_us,
            reading.p99_us,
            reading.reps,
            reading.warmups_discarded,
            reading.units_rebuilt,
            reading.units_total,
            reading.warmup_anomalies,
            match &reading.evidence {
                Some(text) => format!("\"{}\"", escape(text)),
                None => "null".to_owned(),
            },
            escape(&reading.command),
            push_row_breakdown_json(reading),
        );
    }
    let _ = writeln!(text, "  ],");
}

/// The breakdown half of one corpus row's JSON object (§5 W43): the
/// warm cycle's `phases` rows and the FE-boundary `poll` row, or
/// `\"phases\": [], \"poll\": null` when the reading carries none.
fn push_row_breakdown_json(reading: &CorpusReading) -> String {
    let mut text = String::from("\"phases\": [");
    for (index, row) in reading.phases.iter().enumerate() {
        let comma = if index + 1 == reading.phases.len() {
            ""
        } else {
            ","
        };
        let _ = write!(
            text,
            "{{\"phase\": \"{}\", \"us\": {}, \"bytes\": {}, \"count\": {}}}{comma}",
            escape(row.phase),
            row.us,
            row.bytes,
            row.count,
        );
    }
    let _ = write!(text, "], \"poll\": ");
    match reading.poll {
        Some(poll) => {
            let _ = write!(
                text,
                "{{\"p50_us\": {}, \"p99_us\": {}, \"samples\": {}, \"harvest_commits\": {}}}",
                poll.p50_us, poll.p99_us, poll.samples, poll.harvest_commits
            );
        }
        None => {
            text.push_str("null");
        }
    }
    // The per-cycle rows (§5 W45's S1) + the path and coverage clauses:
    // every measured cycle's isolated wall and phase breakdown, whether
    // the cycles rode the resident warm path, and the Forge covered/
    // refused split the plugin's own records show.
    let _ = write!(text, ", \"resident\": {}", reading.resident);
    match &reading.forge_coverage {
        Some(clause) => {
            let _ = write!(text, ", \"forge_coverage\": \"{}\"", escape(clause));
        }
        None => {
            text.push_str(", \"forge_coverage\": null");
        }
    }
    let _ = write!(text, ", \"cycles\": [");
    for (index, row) in reading.cycles.iter().enumerate() {
        let comma = if index + 1 == reading.cycles.len() {
            ""
        } else {
            ","
        };
        let _ = write!(
            text,
            "{{\"cycle\": {}, \"measured\": {}, \"wall_us\": {}, \"units_rebuilt\": {}, \
             \"phases\": [",
            row.cycle, row.measured, row.wall_us, row.units_rebuilt,
        );
        for (pindex, phase) in row.phases.iter().enumerate() {
            let pcomma = if pindex + 1 == row.phases.len() {
                ""
            } else {
                ","
            };
            let _ = write!(
                text,
                "{{\"phase\": \"{}\", \"us\": {}, \"bytes\": {}, \"count\": {}}}{pcomma}",
                escape(phase.phase),
                phase.us,
                phase.bytes,
                phase.count,
            );
        }
        text.push_str("], \"plugin\": ");
        match &row.plugin {
            Some(evidence) => {
                let _ = write!(
                    text,
                    "{{\"ingots_added\": {}, \"fallback_added\": {}, \"mixed_added\": {}, \
                     \"metadata_serves\": {}}}",
                    evidence.ingots_added,
                    evidence.fallback_added,
                    evidence.mixed_added,
                    evidence.metadata_serves
                );
            }
            None => {
                text.push_str("null");
            }
        }
        let _ = write!(text, "}}{comma}");
    }
    text.push(']');
    text
}

fn push_launch_json(text: &mut String, launch: &LaunchSection) {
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
    let _ = writeln!(text, "  ],");
    push_corpus_rows_json(text, &launch.corpus_rows);
    let _ = writeln!(text, "  \"corpora\": [");
    for (index, corpus) in launch.corpora.iter().enumerate() {
        let comma = if index + 1 == launch.corpora.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(
            text,
            "    {{\"name\": \"{}\", \"commit\": \"{}\", \"tree_key\": \"{}\", \"warm_edit\": \"{}\", \"reason\": \"{}\"}}{comma}",
            escape(&corpus.name),
            escape(&corpus.commit),
            escape(&corpus.tree_key),
            escape(corpus.warm_edit),
            escape(&corpus.reason),
        );
    }
    let _ = writeln!(text, "  ],");
    // The comma above closes the corpora array before corpus_notes — the
    // report must stay valid JSON when the array is empty (the W43
    // delivery's micro-debt: nothing parsed the report, so the missing
    // comma survived every render-identity gate).
    let _ = writeln!(text, "  \"corpus_notes\": [");
    for (index, note) in launch.corpus_notes.iter().enumerate() {
        let comma = if index + 1 == launch.corpus_notes.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(text, "    \"{}\"{comma}", escape(note));
    }
    let _ = writeln!(text, "  ]");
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

/// The corpus tier the corpus probe measures against, as the INV-12 tuple
/// records it. The §4.3 protocol constants ride with it: "3 warmup runs
/// discarded; 20 measured reps".
pub const CORPUS_WARMUPS: usize = 3;

/// The §4.3 measured-rep count the corpus probes default to.
pub const CORPUS_REPS: usize = 20;

/// The corpus label the plan pins for the warm-edit gate (§4.3:
/// "`CORPUS-RG`: ripgrep at a pinned git revision; the launch warm-edit
/// gate corpus").
pub const RG_CORPUS_NAME: &str = "CORPUS-RG";

/// One corpus-tier measurement: the §4.3 protocol over real driver builds
/// of a materialized corpus, with the INV-12 corpus label and command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusReading {
    /// The INV-12 corpus label (`CORPUS-9-DEV`, `CORPUS-50`, …).
    pub corpus: String,
    /// The p50 wall across the measured reps, in microseconds.
    pub p50_us: u64,
    /// The p99 wall across the measured reps, in microseconds.
    pub p99_us: u64,
    /// The measured reps (§4.3: 20).
    pub reps: usize,
    /// The warmup cycles discarded before them (§4.3: 3).
    pub warmups_discarded: usize,
    /// The units one warm cycle rebuilt — the granularity INV-04 pins at
    /// unit level ("a behaviour edit changes exactly the reaching roots").
    /// For the cascade row this is the whole DAG (the root edit reaches
    /// every unit).
    pub units_rebuilt: usize,
    /// The corpus's total unit count — the cascade row's denominator
    /// (rebuilt/total is the shape the report carries).
    pub units_total: usize,
    /// Warmup cycles whose rebuild set exceeded the edited unit — the
    /// driver's first-cycle noise, counted honestly per the §4.3 warmup rule
    /// instead of silently discarded. Measured cycles hard-assert the
    /// granularity; an anomaly there is a refusal, never a number.
    ///
    /// The W09/W31 fold transient this once counted — the spurious same-layer
    /// reds at corpus scale — is resolved: `reuse_is_clean` now keys on the
    /// read-list (§3.6 INV-01: a value is valid by its key _or_ its read-list)
    /// and checks the rlib's existence, not its content key, so a sibling that
    /// did not recompile no longer rebuilds on a non-deterministic rlib. A
    /// leaf body edit on a fanin-3 corpus rebuilds exactly the leaf
    /// (`a_fanin_three_leaf_edit_rebuilds_exactly_the_leaf`); this field is
    /// expected to read 0 on a steady runner.
    pub warmup_anomalies: usize,
    /// Which path the reading measured (§5 W39's S1/S2): the stock path
    /// (`stock`) or the plugin path (`plugin` — the `-Zcodegen-backend`
    /// dylib attempt + the CG stock re-invocation per warm cycle).
    pub variant: &'static str,
    /// The plugin-run evidence the row carried (§5 W39's S1: the row
    /// must carry evidence the plugin actually ran): the plugin's own
    /// record kinds found for the edited unit. `None` on the stock path.
    pub evidence: Option<String>,
    /// The exact command the reading belongs to (INV-12).
    pub command: String,
    /// The warm cycle's phase breakdown (§5 W43): where the wall went,
    /// from the LAST measured cycle's build report — the store edges
    /// (open, commit, flush, compaction, flock waits), the content
    /// hashing, the reuse gates, the restore ladder, the metadata
    /// commits, the worker spawns, the dispatched session counts, and
    /// the coordinator's stages. Empty on traces that never built.
    pub phases: Vec<smelt_cas::stats::PhaseRow>,
    /// The FE-boundary poll row over the LAST measured cycle's trace (the
    /// W39 S3 instrumentation): the poll-induced commit latency p50/p99
    /// with the boundary counts — the evidence the `POLL_TICK` decision
    /// rides. `None` when no metadata committed mid-flight.
    pub poll: Option<PollLatencyRow>,
    /// The per-cycle isolated rows (§5 W45's S1): every cycle's own wall,
    /// granularity, phase breakdown, and plugin evidence delta — the
    /// per-cycle warm-edit wall the whole-probe wall must never stand in
    /// for. Empty on readings recorded before the per-cycle
    /// instrumentation (or on the cascade row, whose cycles are the whole
    /// DAG by design).
    pub cycles: Vec<CycleRow>,
    /// Whether the cycles rode the resident warm path (§5 W45's S2) —
    /// `true` is the AFTER (the open store + live pool reused), `false`
    /// the honest BEFORE (the per-cycle re-open measured).
    pub resident: bool,
    /// The Forge coverage clause (§5 W45's S3): the covered/refused split
    /// the plugin's own records show for the edited unit across the
    /// probe, with the fraction named. `None` on the stock variant.
    pub forge_coverage: Option<String>,
}

/// One §4.3 corpus the run recorded: a materialized corpus's identity and
/// the W36 closure ruling for it. A resolution the cache cannot answer
/// records `not-run` with the precise refusing package/version — never a
/// fake row; a resolved closure records `resolved` with its named
/// boundaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusStatus {
    /// The plan's corpus name (`CORPUS-RG`).
    pub name: String,
    /// The pinned commit the checkout was verified against; empty when the
    /// corpus is a generated one.
    pub commit: String,
    /// The tree key the materialization recorded (hex), or empty.
    pub tree_key: String,
    /// The row's stable verdict token: `measured` when the warm-edit probe
    /// ran, `resolved` when the W36 closure ruling resolved (the
    /// boundaries that still refuse a build are named in `reason`),
    /// `not-run` otherwise.
    pub warm_edit: &'static str,
    /// The reason the row stands as it does.
    pub reason: String,
}

/// The corpus-tier readings one run carries, into
/// [`launch_section_with_corpus`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CorpusProbe {
    /// The warm-edit reading, when the corpus probe measured one.
    pub warm_edit: Option<CorpusReading>,
    /// The plugin-path warm-edit reading (§5 W39's S1/S2), when the run
    /// measured one — a separate row, never a relabeled stock row.
    pub warm_edit_plugin: Option<CorpusReading>,
    /// The cascade reading, when the corpus probe measured one.
    pub cascade: Option<CorpusReading>,
    /// The corpora the run recorded (a materialized CORPUS-RG, …).
    pub corpora: Vec<CorpusStatus>,
    /// The corpus probe's honest refusals — a warm cycle that reran past
    /// the edited unit names its reran set here instead of a number
    /// (INV-04's teeth at the seam; the W09 fold transient is the
    /// reported trigger).
    pub corpus_notes: Vec<String>,
}

/// How the corpus-tier cascade probe is pointed at its corpus.
#[derive(Clone, Debug)]
pub struct CascadeOpts {
    /// The materialized corpus's workspace root.
    pub root: std::path::PathBuf,
    /// The members the cascade edit touches — the DAG's roots ([`corpus_roots`]):
    /// every unit reaches them, so a body edit across the roots reaches the
    /// whole DAG, which is the row's measurement surface.
    pub touched: Vec<String>,
    /// The `smelt-driver` binary; `None` lets the driver locate itself
    /// beside this process, then on `PATH`.
    pub driver: Option<std::path::PathBuf>,
    /// How many workers the build pool holds.
    pub workers: usize,
    /// Warmup cycles discarded before the measured reps (§4.3: 3).
    pub warmups: usize,
    /// Measured reps (§4.3: 20).
    pub reps: usize,
    /// The INV-12 corpus label the reading records.
    pub corpus: String,
}

/// The corpus's DAG roots: the workspace members whose manifest names no
/// `[dependencies]` — the generated corpora's layer 0, which every other
/// unit reaches. The cascade edit touches exactly these, so the rebuild
/// reaches the whole DAG.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when a manifest cannot be read, with the
/// path named.
pub fn corpus_roots(corpus_root: &Path) -> Result<Vec<String>, BoundsError> {
    let manifest = fs::read_to_string(corpus_root.join("Cargo.toml")).map_err(|error| {
        BoundsError::Io(format!(
            "{}: {error}",
            corpus_root.join("Cargo.toml").display()
        ))
    })?;
    let mut roots = Vec::new();
    for member in crate::corpus::workspace_members(&manifest) {
        let path = corpus_root.join(&member).join("Cargo.toml");
        let text = fs::read_to_string(&path)
            .map_err(|error| BoundsError::Io(format!("{}: {error}", path.display())))?;
        if !text.contains("[dependencies]") {
            roots.push(member);
        }
    }
    Ok(roots)
}

/// How the corpus-tier warm-edit probe is pointed at its corpus.
#[derive(Clone, Debug)]
pub struct WarmEditOpts {
    /// The materialized corpus's workspace root.
    pub root: std::path::PathBuf,
    /// The member the §4.3 leaf edit lands on (the last workspace member
    /// of a generated corpus: nobody depends on it).
    pub leaf: String,
    /// The `smelt-driver` binary; `None` lets the driver locate itself
    /// beside this process, then on `PATH`.
    pub driver: Option<std::path::PathBuf>,
    /// How many workers the build pool holds.
    pub workers: usize,
    /// Warmup cycles discarded before the measured reps (§4.3: 3).
    pub warmups: usize,
    /// Measured reps (§4.3: 20).
    pub reps: usize,
    /// The INV-12 corpus label the reading records.
    pub corpus: String,
    /// The plugin dylib the variant attempts every unit with (§5 W39's
    /// S1); `None` measures the stock path — through a driver copy with
    /// no dylib beside it, so the pool's auto-located attempt never
    /// relabels a stock row.
    pub plugin: Option<std::path::PathBuf>,
    /// The warm path the cycles ride (§5 W45): `true` opens ONE resident
    /// [`smelt_driver::BuildSession`] and drives every cycle through it —
    /// the open store and the live worker pool are reused, no per-cycle
    /// re-open/re-materialize; `false` re-runs the whole
    /// [`smelt_driver::run_build`] edge every cycle — the honest BEFORE
    /// path the W45 plan line instrumented (the 0.83 s structural store
    /// open + the per-cycle pool re-spawn live here). The AFTER row rides
    /// `true`; the BEFORE row rides `false`; both record their mode in the
    /// row's INV-12 command.
    pub resident: bool,
    /// The extra session flags the cycles compile with (§2.4.3's covered
    /// arm: `-Cdebug-assertions=no` lowers unchecked word arithmetic into
    /// the D-04 v1 subset — the m2 acceptance's own precedent). The row's
    /// INV-12 command names them; empty compiles the default dev flags
    /// (whose checked MIR ops honestly refuse — the refused arm's shape).
    pub flags: Vec<String>,
    /// W49: the leaf's source file, corpus-root-relative — the
    /// receipt-carrying corpus's declared `[[bin]]` path
    /// (`crates/core/main.rs`). `None` keeps the generated-corpus shape
    /// (`<leaf>/src/lib.rs`); the leaf field stays the unit name both
    /// shapes assert the report against.
    pub leaf_path: Option<String>,
}

/// One measured warm cycle's isolated wall and phase breakdown (§5 W45's
/// S1: "the per-cycle warm-edit wall in isolation, with the phase
/// breakdown: store open / incremental reopen / dep-metadata decode / FE
/// plugin attempt / Forge emit / CG / publish"). The row carries what one
/// cycle's build report measured: the coordinator's own phase rows (the
/// store edges, the pool spawns, the publish commits — a warm cycle on
/// the resident path shows the structural `store_open` ABSENT, the honest
/// ≈0; the W46 covered gate's per-probe evidence-store open is accounted
/// under its own `evidence_open` row, the gate's own cost, never the
/// structural open the detector guards), the worker-side rows the sessions
/// reported (`vfs_materialize`, `session_wall` — the incremental reopen
/// and the rustc session the residual is attributed to), and the
/// plugin-path evidence counts for the edited unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleRow {
    /// The cycle's absolute index over `warmups + reps` (the warmups ride
    /// here too — a row whose `measured` is false was discarded).
    pub cycle: usize,
    /// Whether the cycle's wall entered the p50/p99 (past the warmups).
    pub measured: bool,
    /// The cycle's whole wall — edit landed to committed report — in
    /// microseconds.
    pub wall_us: u64,
    /// The units the cycle rebuilt (INV-04's granularity at unit level).
    pub units_rebuilt: usize,
    /// The cycle's phase breakdown (the build report's own rows — the
    /// coordinator's phases plus the worker-side `vfs_materialize` and
    /// `session_wall` rows).
    pub phases: Vec<smelt_cas::stats::PhaseRow>,
    /// The plugin-path evidence delta this cycle (the plugin's records in
    /// the corpus's own store): the Forge emit / stock fallback split the
    /// plan's S3 pins. `None` on the stock variant.
    pub plugin: Option<PluginCycleEvidence>,
}

/// The plugin-path evidence delta one measured cycle carried (§5 W45's
/// S3): what the cycle ADDED to the plugin's own records for the edited
/// unit — Forge ingots emitted (the covered body's `-O0` emit), the
/// fallback record (the per-crate stock re-invocation where the v1
/// subset refuses, honestly named), and the dep-metadata serves the CAS
/// bridge journaled (the decode traffic the §8 floor accounts for).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PluginCycleEvidence {
    /// Ingot keys the cycle added to the edited unit's ingot index (a
    /// covered body re-emits the same content keys — a steady warm cycle
    /// adds 0 here and the coverage fraction carries the emit evidence).
    pub ingots_added: u64,
    /// Whether the cycle added a fallback record for the edited unit —
    /// the honest per-crate stock re-invocation (never relabeled).
    pub fallback_added: bool,
    /// Whether the cycle added a mixed-emit record for the edited unit
    /// (§5 W58): the crate's covered bodies emitted and its refused
    /// bodies stayed on the LLVM tier — partial coverage, never relabeled
    /// as either full coverage or full refusal.
    pub mixed_added: bool,
    /// Metadata serves the bridge journaled across the closure this
    /// cycle (the count delta) — the dep-metadata decode traffic per
    /// cycle.
    pub metadata_serves: u64,
}

/// The ruling one materialized corpus's registry closure records (§5 W36).
///
/// Before W36 the ruling was a blanket `not-run`: any `source = "registry"`
/// line ruled the corpus-tier rows unmeasurable because the driver could
/// not resolve external sources at all. Since W36 the normal-dependency
/// path resolves the lock's pinned registry rows against the local cargo
/// registry cache ([`smelt_driver::build_script::decide_registry_source`]),
/// so the ruling is a REAL resolution attempt: every registry row the lock
/// pins is resolved, and the corpus records `resolved` — with the known
/// W37+ boundaries named (proc-macro crates, bin targets, feature
/// resolution) — or the precise refusing package/version, never a guess
/// and never a blanket claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosureRuling {
    /// The stable verdict token: `resolved` when every registry row's
    /// exact version resolved from the local cache (the boundaries still
    /// standing are named in `reason`); `not-run` when the resolution
    /// refused or the corpus carries no registry closure at all.
    pub verdict: &'static str,
    /// The ruling's reason: the closure's shape, the named boundaries, or
    /// the precise package and version the cache cannot answer.
    pub reason: String,
}

/// Attempt the real closure resolution over a materialized corpus's
/// lockfile: every `source = "registry…"` row against the local cargo
/// registry cache, recursively honest (a cache miss refuses naming the
/// package and version; a neighboring version is never served). Resolved
/// rows classify their boundaries from the cache trees' own manifests:
/// `[lib] proc-macro = true` crates and `[[bin]]` targets are the W37+
/// slices that still refuse a normal-dep build.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the lockfile cannot be read or a
/// resolved tree's manifest cannot be parsed, with the path named.
pub fn corpus_closure_ruling(materialized: &Path) -> Result<ClosureRuling, BoundsError> {
    let lock_path = materialized.join("Cargo.lock");
    let lock_text = fs::read_to_string(&lock_path)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", lock_path.display())))?;
    let lock = smelt_cas::Lockfile::parse(lock_text.as_bytes())
        .map_err(|error| BoundsError::Io(format!("the corpus lockfile: {error}")))?;
    let rows: Vec<&smelt_cas::LockPackage> = lock
        .packages
        .iter()
        .filter(|row| {
            row.source
                .as_deref()
                .is_some_and(|source| source.starts_with("registry"))
        })
        .collect();
    if rows.is_empty() {
        return Ok(ClosureRuling {
            verdict: "not-run",
            reason: "the workspace carries no registry closure; probe it with --warm-edit"
                .to_owned(),
        });
    }

    // The corpus's own boundary facts: the proc-macro libs the W42
    // boundary owns. The W36-era bin-target set is gone — W37 landed bin
    // targets through the stock path, so a bin no longer refuses a build.
    let mut proc_macros: Vec<String> = Vec::new();
    let root_manifest = materialized.join("Cargo.toml");
    if root_manifest.is_file() {
        let bytes = fs::read(&root_manifest)
            .map_err(|error| BoundsError::Io(format!("{}: {error}", root_manifest.display())))?;
        let manifest = smelt_cas::Manifest::parse(&bytes)
            .map_err(|error| BoundsError::Io(format!("{}: {error}", root_manifest.display())))?;
        classify_boundaries(&manifest, &mut proc_macros);
    }

    let mut resolved = 0_usize;
    for row in &rows {
        let sources = smelt_driver::build_script::registry_cache_sources(&row.name)
            .map_err(|error| BoundsError::Io(error.to_string()))?;
        let pinned = smelt_driver::build_script::decide_registry_source(
            &row.name,
            Some(&row.version),
            &lock.packages,
            &sources,
        );
        let tree = match pinned {
            Ok(tree) => tree,
            Err(error) => {
                return Ok(ClosureRuling {
                    verdict: "not-run",
                    reason: format!(
                        "the closure refuses at {} {}: {error}",
                        row.name, row.version
                    ),
                });
            }
        };
        let manifest_path = tree.dir.join("Cargo.toml");
        let bytes = fs::read(&manifest_path)
            .map_err(|error| BoundsError::Io(format!("{}: {error}", manifest_path.display())))?;
        let manifest = smelt_cas::Manifest::parse(&bytes)
            .map_err(|error| BoundsError::Io(format!("{}: {error}", manifest_path.display())))?;
        classify_boundaries(&manifest, &mut proc_macros);
        resolved += 1;
    }

    proc_macros.sort();
    proc_macros.dedup();
    let reason = if proc_macros.is_empty() {
        format!(
            "all {resolved} registry packages in the closure resolve from the local \
             cargo registry cache; the warm-edit probe may run against the corpus \
             (feature resolution is the W40 boundary; registry proc-macro crates \
             are the W42 boundary)"
        )
    } else {
        format!(
            "all {resolved} registry packages resolve from the local cargo registry \
             cache; the boundaries that still refuse a full build are named: \
             proc-macro crates [{}] (the W42 boundary); feature resolution unmodeled \
             (the W40 boundary)",
            proc_macros.join(", ")
        )
    };
    Ok(ClosureRuling {
        verdict: "resolved",
        reason,
    })
}

/// Fold one manifest's boundary fact into the ruling's set: a lib target
/// carrying `proc-macro = true` (the W42 boundary; the W36-era bin-target
/// arm is gone — W37 landed bin targets through the stock path).
fn classify_boundaries(manifest: &smelt_cas::Manifest, proc_macros: &mut Vec<String>) {
    for spec in &manifest.targets {
        if spec.kind == smelt_cas::TargetKind::Lib && spec.proc_macro {
            proc_macros.push(manifest.package.clone());
        }
    }
}

/// Build the workspace's `smelt-driver` binary through the real cargo
/// edge and return its path — the corpus probes' compile seam. `cargo` is
/// a no-op when fresh.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the build fails or the binary does not
/// land, with the diagnostic tail named.
pub fn ensure_driver(workspace_root: &Path) -> Result<PathBuf, BoundsError> {
    let bin = workspace_root.join("target/debug/smelt-driver");
    if bin.is_file() {
        return Ok(bin);
    }
    let output = Command::new("cargo")
        .args(["build", "-p", "smelt-driver"])
        .current_dir(workspace_root)
        .output()
        .map_err(|error| BoundsError::Io(format!("cargo build -p smelt-driver: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
        return Err(BoundsError::Io(format!(
            "cargo build -p smelt-driver failed: {tail}"
        )));
    }
    if bin.is_file() {
        Ok(bin)
    } else {
        Err(BoundsError::Io(format!(
            "{}: the driver binary did not land",
            bin.display()
        )))
    }
}

/// Build the workspace's `smelt-codegen` dylib through the real cargo
/// edge and return its path — the plugin-path probe's `-Zcodegen-backend`
/// attempt seam, the same locator the CLI uses (`crates/smelt/src/run.rs`:
/// build the member, then locate `libsmelt_codegen.so` beside the other
/// targets; §2.4.1).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the build fails or the dylib does not
/// land, with the diagnostic tail named.
pub fn ensure_plugin(workspace_root: &Path) -> Result<PathBuf, BoundsError> {
    let target = workspace_root.join("target").join("debug");
    let plugin = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    if !plugin.is_file() {
        let output = Command::new("cargo")
            .args(["build", "-p", "smelt-codegen"])
            .current_dir(workspace_root)
            .output()
            .map_err(|error| BoundsError::Io(format!("cargo build -p smelt-codegen: {error}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail = stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
            return Err(BoundsError::Io(format!(
                "cargo build -p smelt-codegen failed: {tail}"
            )));
        }
    }
    if plugin.is_file() {
        Ok(plugin)
    } else {
        Err(BoundsError::Io(format!(
            "{}: the plugin dylib did not land",
            plugin.display()
        )))
    }
}

/// Copy the driver binary into a scratch directory with nothing beside it
/// and return the copy's path — the stock probes' deterministic driver.
/// The pool's `plugin: None` auto-locates a `-Zcodegen-backend` dylib
/// beside the driver (`smelt_driver`'s locator), and a workspace that
/// built `smelt-codegen` once carries one, so a stock row driven through
/// the workspace's own target dir would silently ride the plugin path —
/// the `m8_bin_targets` convention, lifted to the harness level.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the copy fails, with both paths named.
pub fn stock_driver_copy(driver: &Path) -> Result<PathBuf, BoundsError> {
    let dir = std::env::temp_dir().join(format!("smelt-stock-driver-{}", std::process::id()));
    fs::create_dir_all(&dir)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", dir.display())))?;
    let copy = dir.join("smelt-driver");
    if !copy.is_file() {
        fs::copy(driver, &copy).map_err(|error| {
            BoundsError::Io(format!(
                "{} → {}: {error}",
                driver.display(),
                copy.display()
            ))
        })?;
    }
    Ok(copy)
}

/// The plugin-run evidence a plugin-path row requires (§5 W39's S1: "the
/// row must carry evidence the plugin actually ran (identity/ingot/
/// fallback records present in the arena) — a `plugin:None` row relabeled
/// `plugin` is forbidden"): which of the plugin's own records are present
/// for the edited unit in the build's records store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginEvidence {
    /// The plugin's own record kinds found for the unit, in the order
    /// probed: `"fallback"` — every plugin-attempted session that hands
    /// codegen to stock rustc (§2.4.5) wrote one, the minimal proof a
    /// plugin session ran on this crate — plus its own `"identity"`
    /// (W10b), `"selection"` (W26), and `"ingot-index"` (§2.4.4) records.
    pub kinds: Vec<&'static str>,
    /// The closure-wide record family the run's store carries, counted
    /// over the corpus's attempt-eligible members — the receipt-carrying
    /// corpus's bin-leaf clause (the root package's `[[bin]]` leaf is
    /// attempt-ineligible: W37 — a bin unit is CG-only, it skips the FE
    /// phase and the §2.4.1 plugin attempt entirely, so its warm cycle
    /// leaves no per-unit record BY DESIGN; the cold build's
    /// attempt→refuse→record chain over the closure's libs is the run's
    /// plugin-run evidence). `None` keeps the per-unit reading.
    pub closure_records: Option<usize>,
}

/// The closure-wide record count the bin-leaf clause reads: how many of
/// the corpus's workspace members carry any of the plugin's own records
/// (the per-crate fallback/identity/selection/ingot-index family) in the
/// run's store. The member's crate name is the member path's final
/// segment, dash-normalized the way the driver normalizes crate names
/// (the W36 `same-file`→`same_file` rule). A plugin:None run writes none
/// of these — the relabel control holds (§5 W39's S1, INV-01).
fn closure_plugin_records(store: &FileStore, root: &Path) -> Result<usize, BoundsError> {
    let manifest_path = root.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", manifest_path.display())))?;
    let present = |key: &Key| store.get(key).ok().flatten().is_some();
    Ok(crate::corpus::workspace_members(&manifest)
        .iter()
        .map(|member| {
            member
                .rsplit('/')
                .next()
                .unwrap_or(member)
                .replace('-', "_")
        })
        .filter(|crate_name| {
            [
                plugin_fallback_key(crate_name),
                crate_identity_key(crate_name),
                selection_key(crate_name),
                crate_ingot_index_key(crate_name),
            ]
            .iter()
            .any(present)
        })
        .count())
}

/// Read the plugin-run evidence for `crate_name` out of the build's
/// records store (`<root>/target/smelt/fallbacks.cas`, the store the
/// coordinator names for the plugin's env-edge writes): the plugin's
/// fallback record plus its own identity/selection/ingot-index records.
/// A store without the fallback record REFUSES — a plugin-path row never
/// records without the plugin's own bytes in the store. The receipt-
/// carrying corpus's bin leaf is the named exception (the closure-wide
/// clause: the bin never attempts, the closure's records vouch the run).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the store is missing or unreadable,
/// or when the plugin left no fallback record for the unit.
pub fn plugin_ran_evidence(root: &Path, crate_name: &str) -> Result<PluginEvidence, BoundsError> {
    let store_path = root.join("target").join("smelt").join("fallbacks.cas");
    let store = FileStore::open(&store_path).map_err(|error| {
        BoundsError::Io(format!(
            "the plugin-path row refuses: no records store at {} ({error}) — the plugin \
             never ran here, and a plugin:None row relabeled \"plugin\" is forbidden \
             (§5 W39's S1)",
            store_path.display()
        ))
    })?;
    // The receipt-carrying corpus's bin leaf (rg_probe_leaf's answer) is
    // attempt-ineligible — W37: a bin unit is CG-only, it skips the FE
    // phase and the plugin attempt entirely, so a per-leaf fallback record
    // can never exist and demanding one would refuse the CORPUS-RG leg
    // forever. The run's plugin evidence is the closure-wide record
    // family: the cold build's attempt→refuse→record chain over the
    // closure's attempt-eligible units, each vouched per-crate in the
    // store. A plugin:None run leaves none of them (INV-01 holds).
    if rg_probe_leaf(root)?.is_some_and(|leaf| leaf.unit_name == crate_name) {
        let count = closure_plugin_records(&store, root)?;
        if count == 0 {
            return Err(BoundsError::Io(format!(
                "the plugin-path row refuses: the plugin left no record for any attempt-eligible \
                 closure member in {} — the warm cycle did not drive the plugin (the edited \
                 {crate_name} bin is CG-only stock, W37), and a plugin:None row relabeled \
                 \"plugin\" is forbidden (§5 W39's S1)",
                store_path.display()
            )));
        }
        return Ok(PluginEvidence {
            kinds: Vec::new(),
            closure_records: Some(count),
        });
    }
    let present = |key: &Key| store.get(key).ok().flatten().is_some();
    let mut kinds: Vec<&'static str> = Vec::new();
    if present(&plugin_fallback_key(crate_name)) {
        kinds.push("fallback");
    }
    if present(&crate_identity_key(crate_name)) {
        kinds.push("identity");
    }
    if present(&selection_key(crate_name)) {
        kinds.push("selection");
    }
    if present(&crate_ingot_index_key(crate_name)) {
        kinds.push("ingot-index");
    }
    if !kinds.contains(&"fallback") {
        return Err(BoundsError::Io(format!(
            "the plugin-path row refuses: the plugin left no fallback record for {crate_name} \
             in {} — the warm cycle did not drive the plugin, and a plugin:None row relabeled \
             \"plugin\" is forbidden (§5 W39's S1)",
            store_path.display()
        )));
    }
    if !kinds.contains(&"identity")
        && !kinds.contains(&"selection")
        && !kinds.contains(&"ingot-index")
    {
        return Err(BoundsError::Io(format!(
            "the plugin-path row refuses: the plugin's own identity/selection/ingot records \
             for {crate_name} are missing from {} — the fallback record alone is not the \
             plugin's run evidence (§5 W39's S1)",
            store_path.display()
        )));
    }
    Ok(PluginEvidence {
        kinds,
        closure_records: None,
    })
}

/// The evidence summary a recorded plugin row carries: the plugin's own
/// record kinds found for the edited unit.
#[must_use]
fn evidence_summary(evidence: &PluginEvidence) -> String {
    evidence.kinds.join("+")
}

/// The corpus-tier warm-edit probe: the §4.3 protocol over the real
/// driver build of the materialized corpus. One cold build primes the
/// stores (its wall is discarded), then `warmups + reps` cycles each
/// append a fresh probe function to the leaf's body and rebuild — every
/// cycle must rebuild exactly the leaf (INV-04 at unit granularity: "a
/// behaviour edit changes exactly the reaching roots"), and only the
/// measured cycles' walls enter the p50/p99. A cycle that rebuilds past
/// the leaf is refused, never recorded — the planted control below proves
/// the refusal has teeth.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when a build fails or a cycle's rebuild
/// granularity breaches INV-04, with the units named.
pub fn probe_warm_edit(opts: &WarmEditOpts) -> Result<CorpusReading, BoundsError> {
    // The stock variant's deterministic driver: a copy of the driver
    // binary with no dylib beside it, so the pool's auto-located
    // `-Zcodegen-backend` attempt never rides the stock row. The plugin
    // variant pins its dylib explicitly (the CLI's locator).
    let driver = opts
        .driver
        .clone()
        .ok_or_else(|| BoundsError::Io("the warm-edit probe needs its driver binary".to_owned()))?;
    let driver = match &opts.plugin {
        Some(_) => driver,
        None => stock_driver_copy(&driver)?,
    };
    let plugin_path = opts.plugin.clone();
    let request = |root: &Path| BuildRequest {
        root: root.to_path_buf(),
        workers: opts.workers,
        driver: Some(driver.clone()),
        plugin: plugin_path.clone(),
        flags: opts.flags.clone(),
        profile: Profile::Dev,
        stock_demand: false,
    };
    // The warm path (§5 W45's S2): `resident` opens ONE `BuildSession` and
    // drives every cycle through it — the open store and the live worker
    // pool are reused (no per-cycle re-open/re-materialize); the one-shot
    // path re-runs the whole `run_build` edge per cycle — the honest
    // BEFORE the plan line instrumented. The row records which path rode.
    let mut resident = if opts.resident {
        Some(
            BuildSession::begin(&request(&opts.root))
                .map_err(|error| BoundsError::Io(format!("warm-edit resident session: {error}")))?,
        )
    } else {
        None
    };
    // The cold build primes the per-root stores; a fresh corpus rebuilds
    // every unit — the premise every warm cycle stands on.
    let cold = match resident.as_mut() {
        Some(session) => session
            .build(&request(&opts.root))
            .map_err(|error| BoundsError::Io(format!("warm-edit cold build: {error}")))?,
        None => run_build(&request(&opts.root))
            .map_err(|error| BoundsError::Io(format!("warm-edit cold build: {error}")))?,
    };
    if cold.already_built {
        return Err(BoundsError::Io(
            "warm-edit cold build: the corpus answered already-built".to_owned(),
        ));
    }
    let rebuilt = cold.units.iter().filter(|unit| unit.rebuilt).count();
    if rebuilt != cold.units.len() {
        return Err(BoundsError::Io(format!(
            "warm-edit cold build: {rebuilt} of {} units rebuilt",
            cold.units.len()
        )));
    }
    // The plugin-path per-cycle evidence (§5 W45's S3): the cumulative
    // counts right after the cold build — every measured cycle's row
    // carries its DELTA against the previous snapshot, so a covered body
    // (Forge emit, no re-invocation) and a refused one (the fallback
    // counter ticks) are read off the plugin's own records, never guessed.
    let mut evidence_before = match plugin_path.as_ref() {
        Some(_) => {
            let counts = plugin_cycle_snapshot(&opts.root, &opts.leaf)?;
            // The evidence read's own store edges are the PROBE's, not the
            // build cycle's: drain the thread-local counters here so the
            // next cycle's phase rows measure the cycle alone.
            let _ = smelt_cas::stats::snapshot();
            Some(counts)
        }
        None => None,
    };
    let mut driver = CycleDriver {
        session: resident.as_mut(),
    };
    let WarmCycleRun {
        walls_us: mut walls,
        units_rebuilt,
        warmup_anomalies,
        last_phases,
        last_poll,
        cycles,
    } = run_warm_cycles(opts, &mut driver, &request, &mut evidence_before)?;
    if let Some(session) = resident.as_mut() {
        session
            .shutdown()
            .map_err(|error| BoundsError::Io(format!("warm-edit session shutdown: {error}")))?;
    }
    walls.sort_unstable();
    let walls_us = walls;
    let p50 = walls_us
        .get(walls_us.len() / 2)
        .copied()
        .ok_or_else(|| BoundsError::Io("no warm-edit reps measured".to_owned()))?;
    let p99 = walls_us.last().copied().unwrap_or(p50);
    // The plugin-path row's evidence clause (§5 W39's S1): the plugin's
    // own records must be in the corpus's records store before the row
    // records — a plugin:None row relabeled "plugin" is forbidden.
    let (variant, evidence) = warm_edit_variant(&opts.root, &opts.leaf, plugin_path.as_ref())?;
    // The Forge coverage clause (§5 W45's S3): the covered/refused split
    // the per-cycle evidence deltas show — a covered body emits (the
    // ingot-write counter ticks, the fallback counter does not), a
    // refused body honestly re-invokes stock (the fallback counter ticks).
    let forge_coverage = forge_coverage_clause(&cycles);
    Ok(CorpusReading {
        corpus: opts.corpus.clone(),
        p50_us: p50,
        p99_us: p99,
        reps: opts.reps,
        warmups_discarded: opts.warmups,
        units_rebuilt,
        units_total: cold.units.len(),
        warmup_anomalies,
        variant,
        evidence,
        command: warm_edit_command(opts, plugin_path.as_ref()),
        phases: last_phases,
        poll: last_poll,
        cycles,
        resident: opts.resident,
        forge_coverage,
    })
}

/// The cumulative plugin evidence one snapshot reads (§5 W45's S3): the
/// plugin's own per-crate counters for the edited unit — fallbacks
/// recorded, ingot sets emitted — plus the metadata serves the CAS
/// bridge journaled across the whole closure (one serve counter per
/// dependency rlib path, summed). Deltas between snapshots ARE the
/// per-cycle evidence; the records themselves are latest-wins and cannot
/// count.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the plugin's records store is
/// missing or unreadable — a plugin snapshot never fabricates zeros.
fn plugin_cycle_snapshot(root: &Path, crate_name: &str) -> Result<PluginCounts, BoundsError> {
    let store_path = root.join("target").join("smelt").join("fallbacks.cas");
    let store = FileStore::open(&store_path).map_err(|error| {
        BoundsError::Io(format!(
            "the per-cycle plugin evidence refuses: no records store at {} ({error})",
            store_path.display()
        ))
    })?;
    let count = |key: &Key| -> Result<u64, BoundsError> {
        match store.get(key).map_err(|error| {
            BoundsError::Io(format!(
                "the per-cycle plugin evidence refuses: {} ({error})",
                store_path.display()
            ))
        })? {
            Some((_, bytes)) => {
                let raw: [u8; 8] = bytes.as_slice().try_into().map_err(|_| {
                    BoundsError::Io(format!(
                        "the per-cycle plugin evidence refuses: a count record at {} is not \
                         8 bytes",
                        store_path.display()
                    ))
                })?;
                Ok(u64::from_le_bytes(raw))
            }
            None => Ok(0),
        }
    };
    let fallback_added = count(&plugin_fallback_count_key(crate_name))?;
    let ingots_added = count(&crate_ingot_write_count_key(crate_name))?;
    let mixed_added = count(&mixed_emit_count_key(crate_name))?;
    // The closure's serve counters: one per dependency rlib path under the
    // driver's out dir. The corpus's members are read off the workspace
    // manifest; a member's rlib rides cargo's dash→underscore crate-name
    // rule (W36's normalization, one crate name links per build).
    let mut metadata_serves = 0_u64;
    let out_dir = root.join("target").join("smelt").join("out");
    let manifest = fs::read_to_string(root.join("Cargo.toml")).map_err(|error| {
        BoundsError::Io(format!("{}: {error}", root.join("Cargo.toml").display()))
    })?;
    for member in crate::corpus::workspace_members(&manifest) {
        let rlib = out_dir.join(format!("lib{}.rlib", member.replace('-', "_")));
        metadata_serves += count(&metadata_serve_count_key(&rlib))?;
    }
    Ok(PluginCounts {
        ingot_writes: ingots_added,
        fallbacks: fallback_added,
        mixed: mixed_added,
        serves: metadata_serves,
    })
}

/// The cumulative counts one plugin-evidence snapshot reads (§5 W45's
/// S3): the plugin's running per-crate counters for the edited unit plus
/// the closure-wide serve counter sum. A measured cycle's row carries
/// the DELTA between consecutive snapshots.
struct PluginCounts {
    /// The ingot-set emit count (cumulative).
    ingot_writes: u64,
    /// The fallback record count (cumulative).
    fallbacks: u64,
    /// The mixed-emit record count (cumulative, §5 W58).
    mixed: u64,
    /// The metadata serve count summed over the closure's rlib paths
    /// (cumulative).
    serves: u64,
}

/// The session flags' INV-12 suffix: ` --flags a,b` when the cycles
/// compiled with extra flags, empty on the default dev flags.
#[must_use]
fn flags_suffix(flags: &[String]) -> String {
    if flags.is_empty() {
        String::new()
    } else {
        format!(" --flags {}", flags.join(","))
    }
}

/// The reading's INV-12 command (§5 W39's S1 + §5 W45's S2): the variant,
/// the warm path, the corpus label, and the dylib/flags the run named —
/// the exact command the recorded row belongs to. Extracted from
/// [`probe_warm_edit`] so the probe stays under the `too_many_lines`
/// threshold (the allow-scan gate forbids inline allows).
#[must_use]
fn warm_edit_command(opts: &WarmEditOpts, plugin: Option<&PathBuf>) -> String {
    let mode = if opts.resident {
        " --warm-resident"
    } else {
        ""
    };
    let dylib = plugin.map_or(String::new(), |dylib| {
        format!(" --plugin-dylib {}", dylib.display())
    });
    format!(
        "xtask bounds --warm-edit{} --corpus {} --workers {}{}{}",
        if opts.plugin.is_some() {
            " --plugin"
        } else {
            ""
        },
        opts.corpus,
        opts.workers,
        mode,
        dylib,
    ) + &flags_suffix(&opts.flags)
}

/// The Forge coverage clause (§5 W45's S3, the W52 artifact-of-record
/// update): the covered/refused split the per-cycle evidence deltas show
/// over the measured cycles. A covered cycle EMITTED (the plugin's
/// ingot-write counter ticked) and the covered gate closed the unit on
/// the linked ingots — the artifact of record is the binding table (§5
/// W52: the covered leaf rides W46's path at corpus scale, the binding
/// table riding the warm cycles through the schedule-order re-links), so
/// no stock re-invocation rides for it. A refused cycle emitted nothing
/// and honestly rode stock alone (§2.4.5), and an R5 link refusal
/// degrades the unit the same measured way. The fallback counter ticks
/// on both arms (the attempt always aborts), so the emit counter, never
/// the fallback counter, is the covered/refused discriminator. Cycles
/// with no plugin evidence carry no clause.
#[must_use]
fn forge_coverage_clause(cycles: &[CycleRow]) -> Option<String> {
    let (mut covered, mut mixed, mut refused) = (0_u64, 0_u64, 0_u64);
    for row in cycles {
        if let Some(evidence) = &row.plugin {
            if evidence.mixed_added {
                mixed += 1;
            } else if evidence.ingots_added > 0 {
                covered += 1;
            } else if evidence.fallback_added {
                refused += 1;
            }
        }
    }
    let attempts = covered + mixed + refused;
    if attempts == 0 {
        return None;
    }
    let pct = covered * 100 / attempts;
    Some(format!(
        "{covered}/{attempts} warm cycles rode Forge emit ({pct} % coverage); {mixed} mixed \
         cycles closed partial (the covered ingots linked, the refused bodies on the stock \
         LLVM tier, §5 W58); {refused} refused the subset and rode stock alone; the covered \
         cycles close covered-done — the linked ingot is the artifact of record, the stock \
         CG re-invocation eliminated (§5 W52)"
    ))
}

/// How the warm cycles run one build (§5 W45's S2): through the resident
/// [`BuildSession`] (the open store + live pool reused) or through the
/// one-shot [`run_build`] edge per cycle (the honest BEFORE). Extracted
/// from [`probe_warm_edit`] so the probe stays under the `too_many_lines`
/// threshold (the allow-scan gate forbids inline allows).
struct CycleDriver<'a> {
    session: Option<&'a mut BuildSession>,
}

impl CycleDriver<'_> {
    /// Run one build cycle the way the probe's warm path names.
    ///
    /// # Errors
    ///
    /// The driver cycle's own error, rendered with the cycle context by
    /// the caller.
    fn run(&mut self, request: &BuildRequest) -> Result<BuildReport, smelt_driver::DriverError> {
        match &mut self.session {
            Some(session) => session.build(request),
            None => run_build(request),
        }
    }
}

/// The warm cycles' collected measurements (§5 W45's S1): the measured
/// walls, the granularity reading, the warmup anomalies, the last
/// measured cycle's breakdown, and the per-cycle rows.
struct WarmCycleRun {
    /// The measured walls, unsorted, in microseconds.
    walls_us: Vec<u64>,
    /// The last measured cycle's rebuilt unit count (INV-04's reading).
    units_rebuilt: usize,
    /// Warmup cycles that breached the granularity (counted, discarded).
    warmup_anomalies: usize,
    /// The LAST measured cycle's phase rows (the W43 breakdown carrier).
    last_phases: Vec<smelt_cas::stats::PhaseRow>,
    /// The LAST measured cycle's FE-boundary poll row.
    last_poll: Option<PollLatencyRow>,
    /// Every measured cycle's isolated row (the W45 per-cycle rows).
    cycles: Vec<CycleRow>,
}

/// Run the §4.3 cycle protocol — `warmups` discarded cycles, then `reps`
/// measured ones — over the probe's cycle driver, collecting the
/// per-cycle rows with their plugin evidence deltas. Extracted from
/// [`probe_warm_edit`] so the probe stays under the `too_many_lines`
/// threshold (the allow-scan gate forbids inline allows).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when a build fails or a measured cycle's
/// rebuild granularity breaches INV-04, with the units named.
fn run_warm_cycles(
    opts: &WarmEditOpts,
    driver: &mut CycleDriver<'_>,
    request: &dyn Fn(&Path) -> BuildRequest,
    evidence_before: &mut Option<PluginCounts>,
) -> Result<WarmCycleRun, BoundsError> {
    let plugin_path = opts.plugin.as_ref();
    let mut walls_us = Vec::with_capacity(opts.reps);
    let mut units_rebuilt = 0_usize;
    let mut warmup_anomalies = 0_usize;
    // The breakdown carrier (§5 W43): the LAST measured cycle's phase
    // rows and poll row — a steady warm cycle's wall decomposition.
    let mut last_phases: Vec<smelt_cas::stats::PhaseRow> = Vec::new();
    let mut last_poll: Option<PollLatencyRow> = None;
    // The per-cycle rows (§5 W45's S1): every measured cycle's isolated
    // wall, granularity, phase breakdown, and plugin evidence delta.
    let mut cycles: Vec<CycleRow> = Vec::with_capacity(opts.reps);
    for cycle in 0..(opts.warmups + opts.reps) {
        edit_member_body(&opts.root, &opts.leaf, opts.leaf_path.as_ref(), cycle)?;
        let started = Instant::now();
        let report = driver
            .run(&request(&opts.root))
            .map_err(|error| BoundsError::Io(format!("warm-edit cycle {cycle}: {error}")))?;
        let wall = started.elapsed();
        let measured = cycle >= opts.warmups;
        if measured {
            last_phases.clone_from(&report.phases);
            last_poll = poll_latency_row(&report.trace);
        }
        let cycle_rebuilt = match assert_rebuilt_exactly(&report, &opts.leaf) {
            Ok(rebuilt) => rebuilt,
            // The §4.3 warmup rule: a warmup cycle's first-session noise
            // (a spurious same-layer red) is counted and discarded, never
            // measured. A measured cycle's breach is a refusal — the row
            // never records a granularity violation as a number.
            Err(error) if !measured => {
                warmup_anomalies += 1;
                let _ = error;
                0
            }
            Err(error) => return Err(error),
        };
        if measured {
            walls_us.push(u64::try_from(wall.as_micros()).unwrap_or(u64::MAX).max(1));
            let plugin = match (plugin_path, evidence_before.as_mut()) {
                (Some(_), Some(before)) => {
                    let after = plugin_cycle_snapshot(&opts.root, &opts.leaf)?;
                    // Drain the probe's own store edges (the evidence
                    // read) — the next cycle's row measures the cycle.
                    let _ = smelt_cas::stats::snapshot();
                    let delta = PluginCycleEvidence {
                        ingots_added: after.ingot_writes.saturating_sub(before.ingot_writes),
                        fallback_added: after.fallbacks > before.fallbacks,
                        mixed_added: after.mixed > before.mixed,
                        metadata_serves: after.serves.saturating_sub(before.serves),
                    };
                    *before = after;
                    Some(delta)
                }
                _ => None,
            };
            units_rebuilt = cycle_rebuilt;
            cycles.push(CycleRow {
                cycle,
                measured,
                wall_us: u64::try_from(wall.as_micros()).unwrap_or(u64::MAX).max(1),
                units_rebuilt: cycle_rebuilt,
                phases: report.phases,
                plugin,
            });
        }
    }
    Ok(WarmCycleRun {
        walls_us,
        units_rebuilt,
        warmup_anomalies,
        last_phases,
        last_poll,
        cycles,
    })
}

/// The row's variant and evidence clause (§5 W39's S1): a plugin run must
/// show its own records in the corpus's records store before the row
/// records — the plugin's fallback/identity/ingot records, summarized by
/// [`evidence_summary`]; a `plugin:None` row relabeled "plugin" is
/// forbidden, so the stock variant carries no evidence at all. Extracted
/// from [`probe_warm_edit`] so the probe stays under the `too_many_lines`
/// threshold (the allow-scan gate forbids inline allows).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the plugin ran but its records are
/// missing from the corpus's store (the probe refuses, never fabricates).
fn warm_edit_variant(
    root: &Path,
    leaf: &str,
    plugin: Option<&PathBuf>,
) -> Result<(&'static str, Option<String>), BoundsError> {
    if plugin.is_none() {
        return Ok(("stock", None));
    }
    let evidence = plugin_ran_evidence(root, leaf)?;
    Ok((
        "plugin",
        Some(match evidence.closure_records {
            // The bin-leaf clause (W37): the edited bin never attempts —
            // the closure-wide chain the cold build recorded vouches the
            // run, and the summary names the boundary honestly.
            Some(count) => format!(
                "plugin ran: {count} closure members' records in \
                 target/smelt/fallbacks.cas — the edited {leaf} bin is CG-only stock (W37, \
                 no plugin attempt per cycle); the cold build's closure-wide \
                 attempt→refuse→record chain is the row's plugin-run evidence"
            ),
            None => format!(
                "plugin ran: {} records for {} in target/smelt/fallbacks.cas",
                evidence_summary(&evidence),
                leaf
            ),
        }),
    ))
}

/// The corpus-tier cascade probe (§4.1's "50-crate cascade" row): one
/// root body edit reaches the whole unit DAG, and the probe times the
/// full-DAG rebuild through the real driver — the reaching shape §1.4
/// names, measured per the §4.3 protocol. Unlike the warm-edit row, the
/// cascade is reaching by definition, so the row is measurable whether or
/// not the W09 fold transient is settled: a cycle that rebuilds fewer
/// units than the DAG holds is a refusal, never a number.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when a build fails or a cycle's rebuild
/// set stops short of the DAG, with the units named.
pub fn probe_cascade(opts: &CascadeOpts) -> Result<CorpusReading, BoundsError> {
    // The cascade's stock-path driver: a copy with no dylib beside it,
    // the same determinism the warm-edit probe applies (the pool's
    // auto-located plugin attempt must never ride a stock row silently).
    let driver = opts
        .driver
        .clone()
        .ok_or_else(|| BoundsError::Io("the cascade probe needs its driver binary".to_owned()))?;
    let driver = stock_driver_copy(&driver)?;
    let request = |root: &Path| BuildRequest {
        root: root.to_path_buf(),
        workers: opts.workers,
        driver: Some(driver.clone()),
        plugin: None,
        flags: Vec::new(),
        profile: Profile::Dev,
        stock_demand: false,
    };
    // The cold build primes the stores; a fresh corpus rebuilds every
    // unit — the premise every cascade cycle stands on.
    let cold = run_build(&request(&opts.root))
        .map_err(|error| BoundsError::Io(format!("cascade cold build: {error}")))?;
    if cold.already_built {
        return Err(BoundsError::Io(
            "cascade cold build: the corpus answered already-built".to_owned(),
        ));
    }
    let units_total = cold.units.len();
    let rebuilt = cold.units.iter().filter(|unit| unit.rebuilt).count();
    if rebuilt != units_total {
        return Err(BoundsError::Io(format!(
            "cascade cold build: {rebuilt} of {units_total} units rebuilt"
        )));
    }
    let mut walls_us = Vec::with_capacity(opts.reps);
    let mut units_rebuilt = 0_usize;
    let mut warmup_anomalies = 0_usize;
    for cycle in 0..(opts.warmups + opts.reps) {
        for member in &opts.touched {
            edit_member_body(&opts.root, member, None, cycle)?;
        }
        let started = Instant::now();
        let report = run_build(&request(&opts.root))
            .map_err(|error| BoundsError::Io(format!("cascade cycle {cycle}: {error}")))?;
        let wall = started.elapsed();
        let measured = cycle >= opts.warmups;
        match assert_rebuilt_everything(&report) {
            Ok(cascade) => units_rebuilt = cascade,
            // The §4.3 warmup rule again: a warmup cycle's shortfall is
            // counted and discarded; a measured cycle's shortfall is a
            // refusal — the row never records a partial cascade.
            Err(error) if !measured => {
                warmup_anomalies += 1;
                let _ = error;
            }
            Err(error) => return Err(error),
        }
        if measured {
            walls_us.push(u64::try_from(wall.as_micros()).unwrap_or(u64::MAX).max(1));
        }
    }
    walls_us.sort_unstable();
    let p50 = walls_us
        .get(walls_us.len() / 2)
        .copied()
        .ok_or_else(|| BoundsError::Io("no cascade reps measured".to_owned()))?;
    let p99 = walls_us.last().copied().unwrap_or(p50);
    Ok(CorpusReading {
        corpus: opts.corpus.clone(),
        p50_us: p50,
        p99_us: p99,
        reps: opts.reps,
        warmups_discarded: opts.warmups,
        units_rebuilt,
        units_total,
        warmup_anomalies,
        variant: "stock",
        evidence: None,
        command: format!(
            "xtask bounds --cascade --corpus {} --workers {}",
            opts.corpus, opts.workers
        ),
        phases: Vec::new(),
        poll: None,
        cycles: Vec::new(),
        resident: false,
        forge_coverage: None,
    })
}

/// The cascade's own assertion: every unit in the report rebuilt. A cycle
/// that stops short names the stragglers — the planted control below
/// proves the refusal has teeth.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when any unit answered reused.
pub fn assert_rebuilt_everything(report: &BuildReport) -> Result<usize, BoundsError> {
    if report.already_built {
        return Err(BoundsError::Io(
            "the cascade answered already-built".to_owned(),
        ));
    }
    let idle: Vec<&str> = report
        .units
        .iter()
        .filter(|unit| !unit.rebuilt)
        .map(|unit| unit.name.as_str())
        .collect();
    if !idle.is_empty() {
        return Err(BoundsError::Io(format!(
            "the cascade stopped short of the DAG: {idle:?} did not rebuild"
        )));
    }
    Ok(report.units.len())
}

/// One warm cycle's source edit: append a fresh probe function to the
/// leaf's source file — deterministic content per cycle, so every cycle's
/// source key differs and the rebuild is a behaviour edit at unit
/// granularity. The file rides `WarmEditOpts.leaf_path` (W49's
/// receipt-corpus `[[bin]]` paths) or the generated-corpus member default.
fn edit_member_body(
    root: &Path,
    member: &str,
    leaf_path: Option<&String>,
    cycle: usize,
) -> Result<(), BoundsError> {
    let source = leaf_path.map_or_else(
        || root.join(member).join("src/lib.rs"),
        |relative| root.join(relative),
    );
    let mut text = fs::read_to_string(&source)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", source.display())))?;
    let _ = writeln!(
        text,
        "pub fn smelt_probe_c{cycle:04}() -> u64 {{ {cycle} }}"
    );
    fs::write(&source, text)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", source.display())))?;
    Ok(())
}

/// INV-04's unit-granularity assertion: the report rebuilt exactly one
/// unit, the named one. Anything wider — the planted root edit below — is
/// refused with the units named, never recorded as a warm reading.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the rebuild set differs from the one
/// expected unit.
pub fn assert_rebuilt_exactly(report: &BuildReport, expected: &str) -> Result<usize, BoundsError> {
    if report.already_built {
        return Err(BoundsError::Io(format!(
            "the edited unit {expected} answered already-built"
        )));
    }
    let rebuilt: Vec<&str> = report
        .units
        .iter()
        .filter(|unit| unit.rebuilt)
        .map(|unit| unit.name.as_str())
        .collect();
    if rebuilt.as_slice() != [expected] {
        return Err(BoundsError::Io(format!(
            "the edit rebuilt past its unit: {rebuilt:?} (expected exactly [{expected}])"
        )));
    }
    Ok(rebuilt.len())
}

/// The corpus status a materialized CORPUS-RG records into the report:
/// the receipt's pin commit and tree key, plus the W36 closure ruling —
/// the REAL resolution attempt over the tree's registry rows (`resolved`
/// with the named W37+ boundaries, or the precise refusing package and
/// version; a tree without registry rows keeps the probe-with-warm-edit
/// prompt, and a tree without a lockfile records that).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the receipt or the lockfile cannot be
/// read, with the path named.
pub fn rg_status(materialized: &Path) -> Result<CorpusStatus, BoundsError> {
    let receipt = materialized.join(crate::corpus::RECEIPT_NAME);
    let text = fs::read_to_string(&receipt)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", receipt.display())))?;
    let commit = crate::corpus::receipt_commit(&text)
        .unwrap_or_default()
        .to_owned();
    let tree_key = crate::corpus::receipt_tree_key(&text)
        .unwrap_or_default()
        .to_owned();
    let lock_path = materialized.join("Cargo.lock");
    let ruling = if lock_path.is_file() {
        corpus_closure_ruling(materialized)?
    } else {
        ClosureRuling {
            verdict: "not-run",
            reason: "the materialized tree carries no lockfile".to_owned(),
        }
    };
    Ok(CorpusStatus {
        name: RG_CORPUS_NAME.to_owned(),
        commit,
        tree_key,
        warm_edit: ruling.verdict,
        reason: ruling.reason,
    })
}

/// The warm-edit leaf a receipt-carrying corpus probes: the unit whose
/// body the §4.3 cycle edits, and the file the edit lands on. On
/// CORPUS-RG every lib member has a dependent (the `grep` facade, the
/// `rg` bin), so the root package's bin — the one unit nothing depends
/// on — is the only leaf whose warm edit can hold INV-04's
/// exactly-one-unit granularity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeafTarget {
    /// The unit name the build report answers (the bin target's name —
    /// `rg`, dashes normalized the way the driver normalizes crate names).
    pub unit_name: String,
    /// The leaf's source file, corpus-root-relative (`crates/core/main.rs`
    /// — the declared `[[bin]]` path, not a member's `src/lib.rs`).
    pub source_path: PathBuf,
}

/// The leaf the corpus-tier warm-edit probe edits on a materialized
/// corpus: a receipt (`smelt-corpus.json`, the `xtask corpus rg`
/// materialization's own record) names the corpus a CORPUS-RG-shaped one,
/// and its root package's `[[bin]]` target is the leaf — unit name and
/// declared source path. A corpus dir without a receipt keeps the
/// generated-corpus leaf path (`None` — the caller's members rule).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the root manifest cannot be read or
/// parsed, or when a receipt-carrying corpus's root package declares no
/// bin target (the leaf cannot resolve).
pub fn rg_probe_leaf(corpus_root: &Path) -> Result<Option<LeafTarget>, BoundsError> {
    if !corpus_root.join(crate::corpus::RECEIPT_NAME).is_file() {
        return Ok(None);
    }
    let manifest_path = corpus_root.join("Cargo.toml");
    let bytes = fs::read(&manifest_path)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", manifest_path.display())))?;
    let manifest = smelt_cas::Manifest::parse(&bytes)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", manifest_path.display())))?;
    let spec = manifest
        .targets
        .iter()
        .find(|spec| spec.kind == smelt_cas::TargetKind::Bin)
        .ok_or_else(|| {
            BoundsError::Io(format!(
                "{}: the root package declares no bin target — the receipt-carrying \
                 corpus's warm-edit leaf cannot resolve",
                manifest_path.display()
            ))
        })?;
    let path = spec
        .path
        .clone()
        .unwrap_or_else(|| format!("src/bin/{}.rs", spec.name));
    Ok(Some(LeafTarget {
        unit_name: spec.name.clone(),
        source_path: PathBuf::from(path),
    }))
}

/// The JSON string escaping the report needs: quotes, backslashes, and
/// control bytes never break the record.
/// The JSON string escaping the harness's renderers need — the report's
/// and the ref-kit bundle's shared rules (quotes, backslashes, and
/// control bytes never break the record).
#[must_use]
pub fn json_escape(text: &str) -> String {
    escape(text)
}

/// The probe target a corpus dir resolves to for a warm-edit probe — the
/// seam BOTH the stock probe and the plugin snapshot probe call, so the
/// variant rows stay the same edit's before/after pair: a receipt-carrying
/// dir is a materialized CORPUS-RG and the target is its root package's
/// bin (the one unit nothing depends on — [`rg_probe_leaf`]); a plain dir
/// keeps the generated-corpus shape (the last workspace member's
/// `src/lib.rs`). The label rides the target so both rows record the same
/// corpus name — a `members.last()` leaf on a CORPUS-RG snapshot edits a
/// dependent lib, the cycle rebuilds past its unit, and INV-04's
/// granularity assertion refuses the §4.3 protocol before the variant row
/// can ever record.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the root manifest cannot be read (the
/// generated-shape fallback), when the members list is empty, or when a
/// receipt-carrying corpus's root package declares no bin target.
pub fn warm_edit_probe_target(corpus_root: &Path) -> Result<ProbeTarget, BoundsError> {
    if let Some(leaf) = rg_probe_leaf(corpus_root)? {
        return Ok(ProbeTarget {
            corpus_root: corpus_root.to_path_buf(),
            leaf: leaf.unit_name,
            leaf_path: Some(leaf.source_path.display().to_string()),
            label: RG_CORPUS_NAME.to_owned(),
        });
    }
    let manifest_path = corpus_root.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", manifest_path.display())))?;
    let members = crate::corpus::workspace_members(&manifest);
    let leaf = members
        .last()
        .cloned()
        .ok_or_else(|| BoundsError::Io("the corpus names no workspace members".to_owned()))?;
    Ok(ProbeTarget {
        corpus_root: corpus_root.to_path_buf(),
        leaf,
        leaf_path: None,
        label: format!("CORPUS-{}", members.len()),
    })
}

/// The target a warm-edit probe resolves for a corpus dir: the root the
/// cycles build, the leaf unit the §4.3 edit lands on, the file the edit
/// writes (`None` keeps the generated shape's `<leaf>/src/lib.rs`), and
/// the INV-12 corpus label the reading records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeTarget {
    /// The corpus root the cycles build (the probe's `WarmEditOpts.root`).
    pub corpus_root: PathBuf,
    /// The leaf unit the build report answers (`WarmEditOpts.leaf`).
    pub leaf: String,
    /// The leaf's source file, corpus-root-relative (`WarmEditOpts.
    /// leaf_path`); `None` keeps the generated-corpus shape.
    pub leaf_path: Option<String>,
    /// The INV-12 corpus label the reading records (`WarmEditOpts.corpus`).
    pub label: String,
}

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
