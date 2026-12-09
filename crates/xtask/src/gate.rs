//! The §5 W15 row-M2 gate harness: the decision core behind
//! `xtask gate g2`.
//!
//! §5 order W15 ("Row-M2 gate harness") names the deliverables this
//! module registers and audits:
//!
//! > "cross-worktree byte-identity test (same content, two checkout
//! >  paths ⇒ identical artifacts); fallback-fires test with planted
//! >  unsupported item; `smelt why` explains every rerun on CORPUS-50
//! >  edit fixtures. Acceptance: `cargo run -p xtask -- gate g2` green."
//!
//! The harness has three parts, following the workspace's
//! sans-IO-core-plus-real-edge convention (`xtask::bounds` runs the real
//! `cargo bench` edge the same way):
//!
//! * [`STAGES`] — the fixed registry of the plan's three gates, each with
//!   its plan citation and the exact `cargo test` invocation whose green
//!   verdict is the stage's acceptance (the real edge; the tests live in
//!   the crates that own the machinery — `smelt-driver` for the identity
//!   and why stages, `smelt-codegen` for the plugin fallback).
//! * [`audit_stages`] — the harness audit: every plan-named stage is
//!   present, cited, and bound to the test target the plan names. The
//!   planted control ([`planted_missing_stage`]) drops a stage and the
//!   audit must catch it (§3.7: a check without a planted bug lacks
//!   teeth).
//! * [`why_explains_every_rerun`] — the why stage's decision core: every
//!   rerun a generation reports must be explained by at least one changed
//!   read group (§1.4: "`smelt why` … Answers from recorded reads, never
//!   guessing"), and every reused unit must read as unchanged — a phantom
//!   explanation is over-invalidation noise (INV-02's under/over direction
//!   the refinement test pins for outputs, pinned here for explanations).
//!   The planted control ([`planted_unexplained_rerun`]) plants one
//!   unexplained rerun and the verdict must name it.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

/// One unit's explanation, distilled from `smelt why`'s per-unit answer:
/// whether its recorded answer changed (the rerun decision) and which
/// read groups changed. The sans-IO verdict core needs nothing more —
/// the driver's `WhySummary` maps onto this without loss (a unit's
/// `WhyReport::changed()` is the group list).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateUnitWhy {
    /// The unit's crate name.
    pub name: String,
    /// Whether the unit reran (its recorded answer changed).
    pub rebuilt: bool,
    /// The changed read groups `smelt why` reports, in plan order.
    pub changed_groups: Vec<String>,
}

/// The why stage's verdict: [`WhyVerdict::Clean`] when every rerun is
/// explained and every reuse is silent, [`WhyVerdict::Unexplained`]
/// otherwise, naming each offending unit with its direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhyVerdict {
    /// Every rerun explained, every reuse silent.
    Clean,
    /// At least one explanation is missing or phantom; the strings name
    /// the units and the direction (`rerun unexplained` /
    /// `reuse explained`).
    Unexplained(Vec<String>),
}

/// The why stage's decision core (§5 W15, third deliverable):
/// "`smelt why` explains every rerun". A rerun with no changed group is
/// an unexplained rerun — an unrecorded read, exactly the lie §3.6
/// invariant 1 forbids ("a key missing an input is a bug"); a reuse with
/// a changed group is a phantom explanation, the over-invalidation
/// direction of INV-02.
#[must_use]
pub fn why_explains_every_rerun(units: &[GateUnitWhy]) -> WhyVerdict {
    let mut unexplained = Vec::new();
    for unit in units {
        if unit.rebuilt && unit.changed_groups.is_empty() {
            unexplained.push(format!("{}: rerun unexplained", unit.name));
        }
        if !unit.rebuilt && !unit.changed_groups.is_empty() {
            unexplained.push(format!("{}: reuse explained (phantom)", unit.name));
        }
    }
    unexplained.sort();
    if unexplained.is_empty() {
        WhyVerdict::Clean
    } else {
        WhyVerdict::Unexplained(unexplained)
    }
}

/// The planted-bug control for the why verdict (§3.7): one rerun with an
/// empty explanation — the answer `smelt why` must never be able to
/// produce honestly. [`why_explains_every_rerun`] must name it.
#[must_use]
pub fn planted_unexplained_rerun() -> Vec<GateUnitWhy> {
    vec![
        GateUnitWhy {
            name: "c000".to_owned(),
            rebuilt: true,
            changed_groups: vec!["source".to_owned()],
        },
        GateUnitWhy {
            name: "c001".to_owned(),
            rebuilt: true,
            changed_groups: vec!["deps".to_owned()],
        },
        GateUnitWhy {
            name: "c003".to_owned(),
            rebuilt: true,
            changed_groups: Vec::new(),
        },
        GateUnitWhy {
            name: "c002".to_owned(),
            rebuilt: false,
            changed_groups: Vec::new(),
        },
    ]
}

/// One registered gate of the row-M2 harness: the plan's deliverable, the
/// citation a reviewer checks it against, and the exact command whose
/// green verdict is the stage's acceptance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stage {
    /// The stage's harness id: `identity`, `fallback`, `why`.
    pub id: &'static str,
    /// The plan order the deliverable names, quoted for the reviewer.
    pub deliverable: &'static str,
    /// The `cargo test` invocation that is the stage's real edge.
    pub command: &'static str,
}

/// The fixed registry (§5 W15's three deliverables, in plan order). The
/// audit reads this; `xtask gate g2` runs it.
pub const STAGES: [Stage; 3] = [
    Stage {
        id: "identity",
        deliverable: "cross-checkout byte-identity test (same content, two \
                      checkout paths ⇒ identical artifacts)",
        command: "cargo test -p smelt-driver --test m2_gate_identity",
    },
    Stage {
        id: "fallback",
        deliverable: "fallback-fires test with planted unsupported item",
        command: "cargo test -p smelt-codegen --test m2_gate_fallback",
    },
    Stage {
        id: "why",
        deliverable: "`smelt why` explains every rerun on CORPUS-50 edit fixtures",
        command: "cargo test -p smelt-driver --test m2_gate_why",
    },
];

/// The stage ids the plan's W15 deliverables name, in plan order.
const PLAN_STAGE_IDS: [&str; 3] = ["identity", "fallback", "why"];

/// The harness audit's findings: what a stage table is missing or
/// misbinds. `Clean` means the table is the plan's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageAudit {
    /// Every plan-named stage present, cited, and bound to its test
    /// target.
    Clean,
    /// The findings, one line each.
    Findings(Vec<String>),
}

/// Audit a stage table against §5 W15's deliverables: every plan-named
/// stage must be present, its `cargo test` invocation must pin the exact
/// test target the harness owns, and each stage must carry its
/// deliverable citation. This is the gate harness's own check — a harness
/// that silently dropped a gate would report G2 green on less than the
/// plan requires.
#[must_use]
pub fn audit_stages(table: &[Stage]) -> StageAudit {
    let mut findings = Vec::new();
    for expected in PLAN_STAGE_IDS {
        let Some(stage) = table.iter().find(|stage| stage.id == expected) else {
            findings.push(format!(
                "the `{expected}` stage is missing from the registry"
            ));
            continue;
        };
        let target = match expected {
            "identity" => "--test m2_gate_identity",
            "fallback" => "--test m2_gate_fallback",
            "why" => "--test m2_gate_why",
            other => unreachable!("the plan's stage ids are fixed: {other}"),
        };
        if !stage.command.contains(target) {
            findings.push(format!(
                "the `{expected}` stage's command does not pin its test target `{target}`"
            ));
        }
        if stage.deliverable.is_empty() {
            findings.push(format!("the `{expected}` stage carries no plan citation"));
        }
    }
    for stage in table {
        if !PLAN_STAGE_IDS.contains(&stage.id) {
            findings.push(format!(
                "the registry carries `{}`, which no plan deliverable names",
                stage.id
            ));
        }
    }
    if findings.is_empty() {
        StageAudit::Clean
    } else {
        StageAudit::Findings(findings)
    }
}

/// The planted-bug control for the harness audit (§3.7): the registry the
/// W15 harness must never ship — the why stage silently dropped, exactly
/// the failure mode a gate harness exists to prevent. [`audit_stages`]
/// must catch it.
#[must_use]
pub fn planted_missing_stage() -> Vec<Stage> {
    STAGES
        .iter()
        .filter(|stage| stage.id != "why")
        .copied()
        .collect()
}

/// The §5 W20 row-M3 gate harness: the registry behind `xtask gate g3`.
///
/// §5 order W20 ("`smelt run`: cold + hot-reload loop") names the
/// acceptance this harness registers:
///
/// > "Acceptance: `cargo run -p xtask -- gate g3` — `run` output ==
/// >  `build` output on CORPUS-2 fixture; edit a function body while
/// >  running ⇒ new behavior observed in the child within the patch
/// >  budget. Control: publish without GOT release store ⇒ child must not
/// >  see half-patched code (DST)."
///
/// Two clauses, two stages — each cited, each bound to the exact
/// `cargo test` target whose green verdict is the stage's acceptance (the
/// tests live in the crate that owns the command: `smelt`). The plan's
/// control rides the hot-edit target, exactly the way the W16 acceptance
/// carries its planted control inside its own test target.
pub const G3_STAGES: [Stage; 2] = [
    Stage {
        id: "run-build",
        deliverable: "`run` output == `build` output on CORPUS-2 fixture",
        command: "cargo test -p smelt --test m3_run_real",
    },
    Stage {
        id: "hot-edit",
        deliverable: "edit a function body while running ⇒ new behavior \
                      observed in the child within the patch budget (the \
                      target also drives the plan's skipped-publish DST \
                      control)",
        command: "cargo test -p smelt --test m3_run_hot",
    },
];

/// The stage ids the plan's W20 acceptance names, in acceptance order.
const G3_PLAN_STAGE_IDS: [&str; 2] = ["run-build", "hot-edit"];

/// Audit a stage table against §5 W20's acceptance: every plan-named
/// stage present, cited, and bound to the test target the acceptance
/// names. The g3 twin of [`audit_stages`].
#[must_use]
pub fn audit_g3_stages(table: &[Stage]) -> StageAudit {
    let mut findings = Vec::new();
    for expected in G3_PLAN_STAGE_IDS {
        let Some(stage) = table.iter().find(|stage| stage.id == expected) else {
            findings.push(format!(
                "the `{expected}` stage is missing from the registry"
            ));
            continue;
        };
        let target = match expected {
            "run-build" => "--test m3_run_real",
            "hot-edit" => "--test m3_run_hot",
            other => unreachable!("the plan's stage ids are fixed: {other}"),
        };
        if !stage.command.contains(target) {
            findings.push(format!(
                "the `{expected}` stage's command does not pin its test target `{target}`"
            ));
        }
        if stage.deliverable.is_empty() {
            findings.push(format!("the `{expected}` stage carries no plan citation"));
        }
    }
    for stage in table {
        if !G3_PLAN_STAGE_IDS.contains(&stage.id) {
            findings.push(format!(
                "the registry carries `{}`, which no plan deliverable names",
                stage.id
            ));
        }
    }
    if findings.is_empty() {
        StageAudit::Clean
    } else {
        StageAudit::Findings(findings)
    }
}

/// The planted-bug control for the g3 audit (§3.7): the registry the W20
/// harness must never ship — the hot-edit stage silently dropped, which
/// would report G3 green on a run command that builds and executes but
/// never hot-patches. [`audit_g3_stages`] must catch it.
#[must_use]
pub fn planted_missing_g3_stage() -> Vec<Stage> {
    G3_STAGES
        .iter()
        .filter(|stage| stage.id != "hot-edit")
        .copied()
        .collect()
}

/// Render the stage table for the gate command's output: one line per
/// stage, id first.
#[must_use]
pub fn render_stages(table: &[Stage]) -> String {
    let mut text = String::new();
    for stage in table {
        let _ = writeln!(
            text,
            "  {:<9} {} — {}",
            stage.id, stage.command, stage.deliverable
        );
    }
    text
}

/// Render a why verdict for the gate command's output.
#[must_use]
pub fn render_verdict(verdict: &WhyVerdict) -> String {
    match verdict {
        WhyVerdict::Clean => "why-explains-every-rerun: clean".to_owned(),
        WhyVerdict::Unexplained(findings) => {
            let mut text = String::from("why-explains-every-rerun: FAILED");
            for finding in findings {
                let _ = write!(text, "\n  {finding}");
            }
            text
        }
    }
}

/// One stage's run record: the command, whether its `cargo test` verdict
/// was green, and the wall time.
#[derive(Clone, Debug)]
pub struct StageRow {
    /// The stage id (the registry's).
    pub id: &'static str,
    /// The exact command the runner executed.
    pub command: String,
    /// Whether the test edge exited green.
    pub passed: bool,
    /// Wall time in microseconds.
    pub duration_us: u64,
}

/// Run the named stages' real edges through `cargo test`, one spawn per
/// stage, in the workspace root — the same real-seam convention
/// [`crate::bounds::run_benches`] applies to the benches. The stage's
/// acceptance is the test binary's green verdict, nothing less.
///
/// # Errors
///
/// Returns the stage's command and spawn failure when `cargo` cannot be
/// started.
pub fn run_stages(
    workspace_root: &Path,
    table: &[Stage],
) -> Result<Vec<StageRow>, (String, std::io::Error)> {
    let mut rows = Vec::with_capacity(table.len());
    for stage in table {
        let started = Instant::now();
        let mut argv = stage.command.split_whitespace();
        let program = argv.next().unwrap_or("cargo");
        let output = Command::new(program)
            .args(argv)
            .current_dir(workspace_root)
            .output()
            .map_err(|error| (stage.command.to_owned(), error))?;
        rows.push(StageRow {
            id: stage.id,
            command: stage.command.to_owned(),
            passed: output.status.success(),
            duration_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        });
    }
    Ok(rows)
}

/// The `gate g2` verdict: green when the audit is clean and every stage's
/// edge passed; the strings name the failures otherwise.
///
/// # Errors
///
/// Returns one line per finding: every audit finding (a registry that is
/// not the plan's), then every red stage with its command.
pub fn gate_verdict(audit: &StageAudit, rows: &[StageRow]) -> Result<(), Vec<String>> {
    let mut failures = Vec::new();
    match audit {
        StageAudit::Clean => {}
        StageAudit::Findings(findings) => failures.extend(findings.iter().cloned()),
    }
    for row in rows {
        if !row.passed {
            failures.push(format!("stage `{}` failed: {}", row.id, row.command));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}
