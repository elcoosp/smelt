//! The §4.3 bounds harness skeleton: run the cas benches, record their
//! verdicts with the INV-12 tuple.
//!
//! §4.3 of `docs/ARCHITECTURE.md`:
//!
//! > "Every recorded number carries `(commit, runner class, corpus,
//! >  command)` — INV-12. … Harness: `cargo run -p xtask -- bounds
//! >  [--check] [--corpus <name>]` writes `perf/bounds.json` with the
//! >  INV-12 tuple per row. `--check` exits nonzero when any enforced
//! >  budget exceeds target × 1.10."
//!
//! §5 order W02 lands the skeleton of that harness: it enumerates the cas
//! benches (`crates/smelt-cas/benches/`), runs each through the real
//! `cargo bench` edge, and records the verdicts into `perf/bounds.json`
//! with the INV-12 tuple per row and every §4.1 target labeled with its
//! basis. The benches carry their own §4.1 budget assertions (each prints
//! its budget against its measurement and asserts the honest drive is
//! clean), so a failed bench row *is* an enforced budget breach past its
//! target — the `--check` rule W02 can already enforce. The decision core
//! stays the cas oracle: [`drive_bounds`] and its planted control are
//! re-pinned by the W02 tests, and W31 wires the measured µs rows into
//! this same report.
//!
//! [`drive_bounds`]: smelt_cas::drive_bounds

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use smelt_cas::{BLAZE_TOLERANCE_PCT, BoundsReport, Metric, bounds_fixture, planted_over_budget};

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
/// trips both the blaze-rule tolerance and the §4.2 hard gate. The W02
/// skeleton records these verdicts; W31 replaces the fixture measurements
/// with real per-row readings.
#[must_use]
pub fn oracle_reports() -> (BoundsReport, BoundsReport) {
    (bounds_fixture(), planted_over_budget())
}

/// Render the report: deterministic JSON — rows in the order recorded,
/// budgets in §4.1 order, the INV-12 tuple in the header and every row's
/// command. Two identical runs render byte-identical text (INV-03).
#[must_use]
pub fn report_json(context: &RunnerContext, rows: &[BenchRow], budgets: &[BudgetRow]) -> String {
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
    let _ = writeln!(text, "  ]");
    let _ = writeln!(text, "}}");
    text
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
) -> Result<PathBuf, BoundsError> {
    fs::create_dir_all(perf_dir)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", perf_dir.display())))?;
    let path = perf_dir.join("bounds.json");
    fs::write(&path, report_json(context, rows, budgets))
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
