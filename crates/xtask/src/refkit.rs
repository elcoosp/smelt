//! The W39 one-command measurement kit (§5 Phase P8, order W39): the
//! maintainer's REF-MAC battery behind a single xtask subcommand.
//!
//! §5 order W39, quoted:
//!
//! > "REF-MAC/D-09/cross-host numbers stay not-run: prepare a one-command
//! >  measurement kit for the maintainer's Mac, claim nothing (§0, INV-12)."
//!
//! The kit is the whole §4.3 battery in one invocation: the cas benches
//! (`bounds --check`'s real `cargo bench` edge), the no-op probe, the
//! warm-edit row in BOTH variants (stock and plugin path, §5 W39's S1/S2)
//! on the plan's corpus, the cascade row, the row-M4 cross-checkout gate
//! (`gate g4`'s stages), and the §2.3.6 FE-boundary poll-latency row
//! (W39's S3 instrumentation). Every leg records its INV-12 tuple —
//! commit, runner class, corpus, command — into `perf/ref-kit.json`.
//!
//! The runner class is DETECTED, never claimed: `REF-MAC` requires the
//! reference macOS arm64 host ([`runner_class_of`]); every other host —
//! this sandbox included — records `DEV-SANDBOX`, and a dev-class bundle
//! gates nothing (§4.3/INV-12: "dev-class numbers gate nothing"). The
//! kit's doc names the one Mac command; the agent runs the kit only to
//! prove it executes end to end, and no REF-MAC/D-09/cross-host number is
//! ever fabricated here (§0).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use smelt_cas::RunnerClass;

use crate::bounds::{
    BoundsError, CORPUS_REPS, CORPUS_WARMUPS, CascadeOpts, RunnerContext, WarmEditOpts,
    cas_bench_names, check_rows, ensure_driver, ensure_plugin, probe_cascade, probe_no_op,
    probe_warm_edit, run_benches, stock_driver_copy,
};
use crate::corpus::{CorpusSpec, PLAN_SEED, Package, generate, write};
use crate::gate::{G4_STAGES, StageAudit, audit_g4_stages, gate_verdict, run_stages};

/// Where the kit's bundle lands, beside the §4.3 report the bounds
/// command writes (`perf/bounds.json`).
pub const REFKIT_JSON: &str = "perf/ref-kit.json";

/// The one command the maintainer runs on the reference Mac (§5 W39: "a
/// one-command measurement kit for the maintainer's Mac"). Recorded into
/// the bundle and the README so the claim travels with the artifact.
pub const MAC_COMMAND: &str = "cargo run -p xtask -- ref-kit --out perf";

/// How one battery leg came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LegStatus {
    /// The leg ran and its verdict is green.
    Green,
    /// The leg ran and its verdict is red; the detail names the failure.
    Red,
    /// The leg refused (or was skipped) on this runner; the detail is the
    /// honest reason — never a fabricated row.
    NotRun,
}

impl LegStatus {
    /// The stable JSON label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Red => "red",
            Self::NotRun => "not-run",
        }
    }
}

/// One battery leg's row: what ran (the exact command), how it landed,
/// and the measured detail it recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefKitLeg {
    /// The leg's stable name (`no-op probe`, `warm-edit stock`, …).
    pub name: String,
    /// The exact command the leg ran (INV-12).
    pub command: String,
    /// How the leg came out.
    pub status: LegStatus,
    /// The leg's measured detail: the p50/p99 row, the stage verdict, or
    /// the honest refusal reason.
    pub detail: String,
}

/// The kit's bundle: the detected runner class, the INV-12 context, one
/// row per battery leg, and the one Mac command the kit exists for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefKitReport {
    /// The detected runner class (INV-12; `DEV-SANDBOX` unless this is the
    /// reference macOS arm64 host).
    pub runner_class: &'static str,
    /// The commit the run measured (`git rev-parse HEAD` via the harness's
    /// real `git` edge).
    pub commit: String,
    /// The corpus label the corpus-tier legs measured (INV-12).
    pub corpus: String,
    /// One row per battery leg, in battery order.
    pub legs: Vec<RefKitLeg>,
    /// The one command the maintainer runs on the reference Mac.
    pub mac_command: &'static str,
}

/// How the kit is pointed at its battery.
#[derive(Clone, Debug)]
pub struct RefKitOpts {
    /// The workspace root (the tree the kit measures).
    pub root: PathBuf,
    /// Where the bundle lands (`<out>/ref-kit.json`).
    pub out: PathBuf,
    /// The generated corpus's crate count (§4.3's CORPUS-50 pins 50).
    pub crates: usize,
    /// The generated corpus's lines per crate (§4.3's CORPUS-50 pins
    /// 10 000).
    pub loc: usize,
    /// Warmup cycles discarded before the measured reps (§4.3: 3).
    pub warmups: usize,
    /// Measured reps per corpus leg (§4.3: 20).
    pub reps: usize,
    /// Whether the benches leg runs (`bounds --check`'s real
    /// `cargo bench` edge over every cas bench). The battery runs it by
    /// default; a dev-class smoke run may skip it — the bundle records
    /// the skip honestly as a not-run leg.
    pub benches: bool,
}

impl RefKitOpts {
    /// The plan's battery: the §4.3 corpus, the §4.3 protocol counts, the
    /// benches leg on.
    #[must_use]
    pub fn plan_default(root: PathBuf) -> Self {
        Self {
            root,
            out: PathBuf::from("perf"),
            crates: 50,
            loc: 10_000,
            warmups: CORPUS_WARMUPS,
            reps: CORPUS_REPS,
            benches: true,
        }
    }
}

/// The runner class a host detects as: `REF-MAC` only on the reference
/// macOS arm64 host (the plan's W01/W18 lane), `DEV-SANDBOX` on
/// everything else — the claim is the host's, never the caller's.
#[must_use]
pub fn runner_class_of(os: &str, arch: &str) -> RunnerClass {
    match (os, arch) {
        ("macos", "aarch64") => RunnerClass::RefMac,
        _ => RunnerClass::DevSandbox,
    }
}

/// One generated corpus's materialization: the workspace root, its leaf
/// member (the warm-edit edit lands there), its DAG roots (the cascade
/// edit touches them).
struct Materialized {
    root: PathBuf,
    leaf: String,
    roots: Vec<String>,
}

/// Generate a fresh corpus under a unique scratch dir and resolve its
/// lockfile offline (the members are path-only; the lock never reaches
/// the network). The warm-edit and cascade legs each need their own
/// stores: the probe's cold build refuses an already-built corpus, and
/// the plugin variant's stores are the plugin path's own.
fn materialize_corpus(opts: &RefKitOpts, tag: &str) -> Result<Materialized, BoundsError> {
    let spec = CorpusSpec::new(opts.crates, opts.loc, 3, PLAN_SEED)
        .map_err(|error| BoundsError::Io(error.to_string()))?;
    let dir = std::env::temp_dir().join(format!(
        "smelt-refkit-{}-{tag}-{}",
        opts.crates,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    write(&generate(&spec), &dir).map_err(|error| BoundsError::Io(error.to_string()))?;
    let lock =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(&dir)
            .status()
            .map_err(|error| BoundsError::Io(format!("generate-lockfile: {error}")))?;
    if !lock.success() {
        return Err(BoundsError::Io(
            "the corpus lockfile did not resolve".to_owned(),
        ));
    }
    let members: Vec<String> = Package::dag(&spec)
        .into_iter()
        .map(|package| package.name)
        .collect();
    let roots = crate::bounds::corpus_roots(&dir)?;
    Ok(Materialized {
        leaf: members
            .last()
            .cloned()
            .ok_or_else(|| BoundsError::Io("the corpus has no leaf".to_owned()))?,
        roots,
        root: dir,
    })
}

/// Run the full battery and write the bundle. Every leg's refusal is
/// recorded as its row's honest state — the kit never stops the battery
/// to hide a red leg, and never records a refused leg as a number.
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the driver or the plugin dylib cannot
/// be built, or the bundle cannot be written.
pub fn run_ref_kit(opts: &RefKitOpts) -> Result<RefKitReport, BoundsError> {
    let runner = runner_class_of(std::env::consts::OS, std::env::consts::ARCH);
    let context = RunnerContext::detect(&opts.root);
    let corpus_label = format!("CORPUS-{}", opts.crates);
    let mut legs: Vec<RefKitLeg> = Vec::new();

    // Leg 1 — the §2.1 no-op seam (§4.3 protocol, 3 + 20 reps).
    legs.push(no_op_leg());

    // The driver and the plugin dylib: the corpus legs' compile seam and
    // the plugin variant's `-Zcodegen-backend` attempt.
    let driver = ensure_driver(&opts.root)?;
    let plugin = ensure_plugin(&opts.root)?;
    // The no-plugin legs' deterministic driver: a copy with no dylib
    // beside it, so the auto-located `-Zcodegen-backend` attempt never
    // rides a leg that records the stock path (the m8_bin_targets
    // convention).
    let stock = stock_driver_copy(&driver)?;

    // Leg 2 — the §4.1 warm-edit row, stock variant, on the plan's corpus.
    let stock_corpus = materialize_corpus(opts, "stock")?;
    legs.push(warm_edit_leg(
        "warm-edit stock",
        &WarmEditOpts {
            flags: Vec::new(),
            leaf_path: None,
            resident: false,
            root: stock_corpus.root.clone(),
            leaf: stock_corpus.leaf.clone(),
            driver: Some(stock.clone()),
            workers: 1,
            warmups: opts.warmups,
            reps: opts.reps,
            corpus: corpus_label.clone(),
            plugin: None,
        },
    ));

    // Leg 3 — the same row through the plugin path (§5 W39 S1): the dylib
    // the CLI's locator builds, the fallbacks store's records as the
    // plugin-run evidence.
    let plugin_corpus = materialize_corpus(opts, "plugin")?;
    legs.push(warm_edit_leg(
        "warm-edit plugin",
        &WarmEditOpts {
            flags: Vec::new(),
            leaf_path: None,
            resident: false,
            root: plugin_corpus.root.clone(),
            leaf: plugin_corpus.leaf.clone(),
            driver: Some(driver.clone()),
            workers: 1,
            warmups: opts.warmups,
            reps: opts.reps,
            corpus: corpus_label.clone(),
            plugin: Some(plugin.clone()),
        },
    ));

    // Leg 4 — the cascade row (§4.1's "50-crate cascade").
    let cascade_corpus = materialize_corpus(opts, "cascade")?;
    legs.push(cascade_leg(&CascadeOpts {
        root: cascade_corpus.root.clone(),
        touched: cascade_corpus.roots.clone(),
        driver: Some(stock.clone()),
        workers: 1,
        warmups: opts.warmups,
        reps: opts.reps,
        corpus: corpus_label.clone(),
    }));

    // Leg 5 — the §2.3.6 FE-boundary poll-latency row (W39 S3): a fresh
    // corpus's cold build through the real two-phase scheduler, its
    // mid-flight commits' latency summarized.
    let poll_corpus = materialize_corpus(opts, "poll")?;
    legs.push(poll_leg(&poll_corpus.root, &stock, opts.crates));

    // Leg 6 — the row-M4 cross-checkout gate (§5 W25), its real
    // `cargo test` stages.
    legs.push(gate_g4_leg(&opts.root));

    // Leg 7 — the cas benches through the real `cargo bench` edge
    // (`bounds --check`'s surface), unless the run skipped them.
    legs.push(benches_leg(opts, &context));

    let report = RefKitReport {
        runner_class: runner.label(),
        commit: context.commit.clone(),
        corpus: corpus_label,
        legs,
        mac_command: MAC_COMMAND,
    };
    write_bundle(&opts.out, &report)?;
    Ok(report)
}

/// The no-op probe leg (§4.3's 3 warmups + 20 reps over the real seam).
fn no_op_leg() -> RefKitLeg {
    let command = "xtask ref-kit (probe_no_op: the §2.1 no-op seam)".to_owned();
    match probe_no_op() {
        Ok(reading) => RefKitLeg {
            name: "no-op probe".to_owned(),
            command,
            status: LegStatus::Green,
            detail: format!(
                "no-op p50 {} µs / p99 {} µs over {} reps ({} warmups discarded)",
                reading.p50_us, reading.p99_us, reading.reps, reading.warmups_discarded
            ),
        },
        Err(error) => RefKitLeg {
            name: "no-op probe".to_owned(),
            command,
            status: LegStatus::NotRun,
            detail: error.to_string(),
        },
    }
}

/// One warm-edit leg: the §4.3 protocol over the real driver build of a
/// generated corpus. A refusal is the row's honest state, never a number.
fn warm_edit_leg(name: &str, warm_opts: &WarmEditOpts) -> RefKitLeg {
    let command = warm_edit_command(name, warm_opts);
    match probe_warm_edit(warm_opts) {
        Ok(reading) => RefKitLeg {
            name: name.to_owned(),
            command,
            status: LegStatus::Green,
            detail: corpus_detail(&reading),
        },
        Err(error) => RefKitLeg {
            name: name.to_owned(),
            command,
            status: LegStatus::NotRun,
            detail: error.to_string(),
        },
    }
}

/// The cascade leg: the root-body edit that reaches the whole DAG.
fn cascade_leg(cascade_opts: &CascadeOpts) -> RefKitLeg {
    let command = format!(
        "xtask ref-kit (probe_cascade --corpus {} --workers {})",
        cascade_opts.corpus, cascade_opts.workers
    );
    match probe_cascade(cascade_opts) {
        Ok(reading) => RefKitLeg {
            name: "cascade".to_owned(),
            command,
            status: LegStatus::Green,
            detail: corpus_detail(&reading),
        },
        Err(error) => RefKitLeg {
            name: "cascade".to_owned(),
            command,
            status: LegStatus::NotRun,
            detail: error.to_string(),
        },
    }
}

/// The poll-latency leg (W39 S3): a cold build through the real
/// two-phase scheduler, the mid-flight metadata commits' latency (the
/// file's last write → the coordinator's commit) summarized. The build's
/// edge rules are audited here too — the stability control's own seam.
fn poll_leg(corpus_root: &Path, stock_driver: &Path, crates: usize) -> RefKitLeg {
    let command =
        format!("xtask ref-kit (run_build cold --corpus CORPUS-{crates} --workers 2, poll row)");
    let request = smelt_driver::BuildRequest {
        root: corpus_root.to_path_buf(),
        workers: 2,
        driver: Some(stock_driver.to_path_buf()),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let started = Instant::now();
    let report = match smelt_driver::run_build(&request) {
        Ok(report) => report,
        Err(error) => {
            return RefKitLeg {
                name: "FE-boundary poll latency".to_owned(),
                command,
                status: LegStatus::NotRun,
                detail: error.to_string(),
            };
        }
    };
    let _ = started.elapsed();
    let audit = report.trace.audit();
    if !audit.violations.is_empty() {
        return RefKitLeg {
            name: "FE-boundary poll latency".to_owned(),
            command,
            status: LegStatus::Red,
            detail: format!("edge-rule violations: {:?}", audit.violations),
        };
    }
    match smelt_driver::poll_latency_row(&report.trace) {
        Some(row) => RefKitLeg {
            name: "FE-boundary poll latency".to_owned(),
            command,
            status: LegStatus::Green,
            detail: format!(
                "poll-induced commit latency p50 {} µs / p99 {} µs over {} mid-flight commits \
                 (POLL_TICK = {} ms; {} outcome-harvest commits)",
                row.p50_us,
                row.p99_us,
                row.samples,
                smelt_driver::poll_tick_ms(),
                row.harvest_commits
            ),
        },
        None => RefKitLeg {
            name: "FE-boundary poll latency".to_owned(),
            command,
            status: LegStatus::NotRun,
            detail: "no mid-flight metadata commit: the build resolved every FE at outcome \
                     harvest, so the cadence never gated a dependent"
                .to_owned(),
        },
    }
}

/// The gate g4 leg: the row-M4 cross-checkout stages' real `cargo test`
/// edges, audited against the plan's registry first.
fn gate_g4_leg(root: &Path) -> RefKitLeg {
    let command = "xtask ref-kit (gate g4 stages: cargo test --test m4_gate_cross_checkout \
                   | --test w25_gate_g4)"
        .to_owned();
    let audit = audit_g4_stages(&G4_STAGES);
    let rows = match run_stages(root, &G4_STAGES) {
        Err((stage, error)) => {
            return RefKitLeg {
                name: "gate g4 cross-checkout".to_owned(),
                command,
                status: LegStatus::NotRun,
                detail: format!("{stage}: {error}"),
            };
        }
        Ok(rows) => rows,
    };
    if let StageAudit::Findings(findings) = &audit {
        return RefKitLeg {
            name: "gate g4 cross-checkout".to_owned(),
            command,
            status: LegStatus::Red,
            detail: format!("audit findings: {findings:?}"),
        };
    }
    match gate_verdict(&audit, &rows) {
        Ok(()) => RefKitLeg {
            name: "gate g4 cross-checkout".to_owned(),
            command,
            status: LegStatus::Green,
            detail: format!(
                "{} stages green ({})",
                rows.len(),
                rows.iter().map(|row| row.id).collect::<Vec<_>>().join(", ")
            ),
        },
        Err(failures) => RefKitLeg {
            name: "gate g4 cross-checkout".to_owned(),
            command,
            status: LegStatus::Red,
            detail: failures.join("; "),
        },
    }
}

/// The benches leg: every cas bench through the real `cargo bench` edge,
/// judged by the `--check` rule. A skipped leg records not-run honestly.
fn benches_leg(opts: &RefKitOpts, context: &RunnerContext) -> RefKitLeg {
    let command =
        "xtask ref-kit (bounds --check: cargo bench -p smelt-cas --bench <name>)".to_owned();
    if !opts.benches {
        return RefKitLeg {
            name: "cas benches (bounds --check)".to_owned(),
            command,
            status: LegStatus::NotRun,
            detail: "the run skipped the benches leg (a dev-class smoke run); the maintainer's \
                     battery runs it"
                .to_owned(),
        };
    }
    let bench_dir = opts.root.join("crates/smelt-cas/benches");
    let run = || -> Result<String, String> {
        let names = cas_bench_names(&bench_dir).map_err(|error| error.to_string())?;
        let rows = run_benches(&opts.root, &names).map_err(|error| error.to_string())?;
        let verdict = check_rows(&rows);
        let failed: Vec<&str> = rows.iter().filter_map(|row| row.status.reason()).collect();
        if verdict == 0 {
            Ok(format!(
                "{} benches green under the §4.2 budget assertions ({} total; commit {})",
                rows.len() - failed.len(),
                rows.len(),
                context.commit
            ))
        } else {
            Err(format!(
                "{} bench rows failed: {}",
                failed.len(),
                failed.join(" | ")
            ))
        }
    }();
    match run {
        Ok(detail) => RefKitLeg {
            name: "cas benches (bounds --check)".to_owned(),
            command,
            status: LegStatus::Green,
            detail,
        },
        Err(detail) => RefKitLeg {
            name: "cas benches (bounds --check)".to_owned(),
            command,
            status: LegStatus::Red,
            detail,
        },
    }
}

/// The warm-edit leg's INV-12 command: the variant, the corpus label, the
/// worker count, and — for the plugin variant — the dylib path the
/// locator produced.
fn warm_edit_command(name: &str, warm_opts: &WarmEditOpts) -> String {
    let variant = match warm_opts.plugin {
        Some(_) => "--plugin",
        None => "--warm-edit",
    };
    let plugin = warm_opts.plugin.as_ref().map_or_else(String::new, |path| {
        format!(" --plugin-dylib {}", path.display())
    });
    format!(
        "xtask ref-kit ({name}: bounds {variant} --corpus {} --workers {}{plugin})",
        warm_opts.corpus, warm_opts.workers
    )
}

/// A corpus reading's measured detail: the §4.3 protocol fields and the
/// INV-04 granularity the row carried.
fn corpus_detail(reading: &crate::bounds::CorpusReading) -> String {
    format!(
        "{} [{}]: p50 {} µs / p99 {} µs over {} reps ({} warmups discarded, {} of {} units \
         rebuilt, {} warmup anomalies)",
        reading.corpus,
        reading.variant,
        reading.p50_us,
        reading.p99_us,
        reading.reps,
        reading.warmups_discarded,
        reading.units_rebuilt,
        reading.units_total,
        reading.warmup_anomalies
    )
}

/// Render the bundle: deterministic JSON — the INV-12 header, one row per
/// leg in battery order, the one Mac command last. Two identical runs
/// render byte-identical text (INV-03).
#[must_use]
pub fn bundle_json(report: &RefKitReport) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "{{");
    let _ = writeln!(text, "  \"generator\": \"xtask ref-kit 1\",");
    let _ = writeln!(text, "  \"commit\": \"{}\",", escape(&report.commit));
    let _ = writeln!(
        text,
        "  \"runner_class\": \"{}\",",
        escape(report.runner_class)
    );
    let _ = writeln!(text, "  \"corpus\": \"{}\",", escape(&report.corpus));
    let _ = writeln!(text, "  \"legs\": [");
    for (index, leg) in report.legs.iter().enumerate() {
        let comma = if index + 1 == report.legs.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(
            text,
            "    {{\"name\": \"{}\", \"command\": \"{}\", \"status\": \"{}\", \"detail\": \
             \"{}\"}}{comma}",
            escape(&leg.name),
            escape(&leg.command),
            escape(leg.status.label()),
            escape(&leg.detail),
        );
    }
    let _ = writeln!(text, "  ],");
    let _ = writeln!(
        text,
        "  \"mac_command\": \"{}\"",
        escape(report.mac_command)
    );
    let _ = writeln!(text, "}}");
    text
}

/// Write the bundle beside the §4.3 report the bounds command writes:
/// `<out>/ref-kit.json` ([`REFKIT_JSON`] names the conventional path).
///
/// # Errors
///
/// Returns [`BoundsError::Io`] when the directory or the file cannot be
/// written, with the path named.
pub fn write_bundle(out: &Path, report: &RefKitReport) -> Result<PathBuf, BoundsError> {
    fs::create_dir_all(out)
        .map_err(|error| BoundsError::Io(format!("{}: {error}", out.display())))?;
    let path = out.join("ref-kit.json");
    fs::write(&path, bundle_json(report))
        .map_err(|error| BoundsError::Io(format!("{}: {error}", path.display())))?;
    Ok(path)
}

/// The JSON string escaping the bundle needs: quotes, backslashes, and
/// control bytes never break the record — the §4.3 report's own rules.
fn escape(text: &str) -> String {
    crate::bounds::json_escape(text)
}
