//! The `xtask` binary: the argv edge of the §4.3 task runner (§5 W02,
//! §5 W15, §5 W20, §5 W25, §5 W31). `corpus gen` writes a §4.3 corpus;
//! `bounds [--check]` runs the cas benches, probes the real no-op seam,
//! and records `perf/bounds.json` with the INV-12 tuple, the measured µs
//! rows, the §4.3 launch verdict, and the W31 checklist; `gate g2`,
//! `gate g3`, and `gate g4` run the row-M2 (§5 W15), row-M3 (§5 W20), and
//! row-M4 (§5 W25) gate harnesses and answer the plan's acceptances;
//! `gate` with no row action runs the CI gates locally (fmt, clippy, the
//! allow-attribute scan, tests) and prints a summary (§5 W93). All
//! logic lives in the `xtask` library so the acceptance tests drive the
//! same surface both ways.
//!
//! Exit codes follow the CLI contract's shape (§2.1): `0` success, `1`
//! command failure, `2` usage error.

// The load-bearing `extern crate` block every target that links
// `smelt-driver` needs: the driver drives the pinned nightly's
// `rustc_private` libraries, and the linkage must reach every final
// binary the crate graph produces.
#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::ExitCode;

use xtask::bounds::{
    CORPUS_REPS, CORPUS_WARMUPS, PERF_JSON, RowStatus, RunnerContext, WarmEditOpts, budget_rows,
    cas_bench_names, check_rows, ensure_driver, launch_section_with_corpus, probe_cascade,
    probe_no_op, probe_warm_edit, rg_status, run_benches, write_report,
};
use xtask::corpus::{
    CorpusSpec, Package, fetch_registry_closure, generate, materialize, record_registry_fetch,
    rg_source, tree_key, write,
};
use xtask::gate::{
    G3_STAGES, G4_STAGES, STAGES, StageAudit, audit_g3_stages, audit_g4_stages, audit_stages,
    gate_verdict, render_stages, run_stages,
};
use xtask::refkit::run_ref_kit;
use xtask::trace;

/// The default seed: the plan's own name, `SMELT`, as its bytes.
const DEFAULT_SEED: u64 = 0x0053_4D45_4C54;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    match dispatch(&argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => {
            eprintln!("error: {message}");
            eprint!("{}", usage());
            ExitCode::from(2)
        }
        Err(Failure::Run(message)) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
        Err(Failure::Status(code)) => ExitCode::from(code),
    }
}

/// How a dispatch can fail: usage mistakes exit 2, run failures exit 1.
enum Failure {
    /// The argv does not fit the command surface.
    Usage(String),
    /// The command ran and failed; the message names the context.
    Run(String),
    /// A child tool failed; the status propagates as-is.
    Status(u8),
}

fn dispatch(argv: &[String]) -> Result<(), Failure> {
    let rest = argv.iter().skip(1).map(String::as_str).collect::<Vec<_>>();
    let Some(head) = rest.first() else {
        return Err(Failure::Usage("no command given".to_owned()));
    };
    match *head {
        "corpus" => corpus_command(&rest[1..]),
        "bounds" => bounds_command(&rest[1..]),
        "gate" => gate_command(&rest[1..]),
        "ref-kit" => refkit_command(&rest[1..]),
        "perf" => perf_command(&rest[1..]),
        "trace" => trace_command(&rest[1..]),
        "--help" | "-h" => {
            print!("{}", usage());
            Ok(())
        }
        other => Err(Failure::Usage(format!("unknown command `{other}`"))),
    }
}

/// `xtask perf [--only ROW]... [--report FILE] [--strict] [--dry-run]`:
/// measure the CLI rows through `scripts/perf-measure.py`, then gate the
/// report through `scripts/perf-ratchet.py`; both tools' output is printed
/// and the ratchet's status is the exit status. `--dry-run` prints the
/// exact commands without running them.
fn perf_command(args: &[&str]) -> Result<(), Failure> {
    let mut only: Vec<String> = Vec::new();
    let mut report = PathBuf::from("perf/report.json");
    let mut strict = false;
    let mut dry_run = false;
    let mut flags = args.iter();
    while let Some(flag) = flags.next() {
        let mut value = |flag: &str| -> Result<String, Failure> {
            flags
                .next()
                .copied()
                .map(str::to_owned)
                .ok_or_else(|| Failure::Usage(format!("`{flag}` needs a value")))
        };
        match *flag {
            "--only" => only.push(value("--only")?),
            "--report" => report = PathBuf::from(value("--report")?),
            "--strict" => strict = true,
            "--dry-run" => dry_run = true,
            other => return Err(Failure::Usage(format!("unknown perf flag `{other}`"))),
        }
    }
    let root = workspace_root();
    let report = if report.is_absolute() {
        report
    } else {
        root.join(report)
    };
    let mut measure = vec![
        "python3".to_owned(),
        root.join("scripts/perf-measure.py").display().to_string(),
    ];
    for row in &only {
        measure.push("--only".to_owned());
        measure.push(row.clone());
    }
    measure.push("--out".to_owned());
    measure.push(report.display().to_string());
    let mut ratchet = vec![
        "python3".to_owned(),
        root.join("scripts/perf-ratchet.py").display().to_string(),
        "--baselines".to_owned(),
        root.join("perf/baselines.json").display().to_string(),
        "--report".to_owned(),
        report.display().to_string(),
    ];
    if strict {
        ratchet.push("--strict".to_owned());
    }
    if dry_run {
        println!("{}", shell_join(&measure));
        println!("{}", shell_join(&ratchet));
        return Ok(());
    }
    run_perf_tool(&measure, &root)?;
    run_perf_tool(&ratchet, &root)
}

/// Print and run one perf tool command from the workspace root; a missing
/// interpreter is an honest run failure, and a child's status propagates.
fn run_perf_tool(argv: &[String], root: &Path) -> Result<(), Failure> {
    let program = &argv[0];
    let output = Command::new(program)
        .args(&argv[1..])
        .current_dir(root)
        .output()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Failure::Run(format!(
                    "`{program}` not found on PATH — python3 is required for `xtask perf`"
                ))
            } else {
                Failure::Run(format!("could not run `{program}`: {error}"))
            }
        })?;
    print!("{}", String::from_utf8_lossy(&output.stdout));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    if output.status.success() {
        return Ok(());
    }
    let code = output
        .status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1);
    Err(Failure::Status(code))
}

/// Render an argv as one shell-like line for `--dry-run`.
fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if arg.is_empty() || arg.chars().any(char::is_whitespace) {
                format!("'{}'", arg.replace('\'', "'\\''"))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `xtask ref-kit [--root DIR] [--out DIR] [--crates N] [--loc N]
/// [--warmups N] [--reps N] [--no-benches]`: the one-command measurement
/// kit (§5 W39) — the full §4.3 battery, the runner class detected (never
/// claimed), the INV-12 bundle written beside the §4.3 report.
fn refkit_command(args: &[&str]) -> Result<(), Failure> {
    let mut root = workspace_root();
    let mut out = PathBuf::from("perf");
    let mut crates = 50_usize;
    let mut loc = 10_000_usize;
    let mut warmups = CORPUS_WARMUPS;
    let mut reps = CORPUS_REPS;
    let mut benches = true;
    let mut flags = args.iter();
    while let Some(flag) = flags.next() {
        let mut value = |flag: &str| -> Result<String, Failure> {
            flags
                .next()
                .copied()
                .map(str::to_owned)
                .ok_or_else(|| Failure::Usage(format!("`{flag}` needs a value")))
        };
        match *flag {
            "--root" => root = PathBuf::from(value("--root")?),
            "--out" => out = PathBuf::from(value("--out")?),
            "--crates" => crates = parse_count(&value("--crates")?, "--crates")?,
            "--loc" => loc = parse_count(&value("--loc")?, "--loc")?,
            "--warmups" => warmups = parse_count(&value("--warmups")?, "--warmups")?,
            "--reps" => reps = parse_count(&value("--reps")?, "--reps")?,
            "--no-benches" => benches = false,
            other => return Err(Failure::Usage(format!("unknown ref-kit flag `{other}`"))),
        }
    }
    let opts = xtask::refkit::RefKitOpts {
        root,
        out,
        crates,
        loc,
        warmups,
        reps,
        benches,
    };
    let report = run_ref_kit(&opts).map_err(|error| Failure::Run(error.to_string()))?;
    println!(
        "ref-kit: runner class {} (detected, never claimed) — commit {} — corpus {}",
        report.runner_class, report.commit, report.corpus
    );
    for leg in &report.legs {
        println!(
            "  leg {}: {} — {}",
            leg.name,
            leg.status.label(),
            leg.detail
        );
    }
    println!(
        "bundle: {}/{} — the INV-12 tuple per leg",
        opts.out.display(),
        xtask::refkit::REFKIT_JSON
            .rsplit('/')
            .next()
            .unwrap_or("ref-kit.json")
    );
    println!(
        "the maintainer's one Mac command: {}",
        xtask::refkit::MAC_COMMAND
    );
    let red_legs: Vec<&str> = report
        .legs
        .iter()
        .filter(|leg| leg.status == xtask::refkit::LegStatus::Red)
        .map(|leg| leg.name.as_str())
        .collect();
    if !red_legs.is_empty() {
        return Err(Failure::Run(format!(
            "ref-kit legs red: {}",
            red_legs.join(", ")
        )));
    }
    Ok(())
}

/// `xtask corpus gen --crates N --loc L --fanin F [--seed S] [--out DIR]`:
/// generate the §4.3 corpus, write it, report the tree key.
/// `xtask corpus rg [--out DIR]`: materialize the §4.3 CORPUS-RG —
/// ripgrep at its pinned revision, through the real `git` edge — verify
/// the checkout against the pin, and write the receipt the bounds
/// harness reads (`bounds --rg-dir`).
fn corpus_command(args: &[&str]) -> Result<(), Failure> {
    let Some(action) = args.first() else {
        return Err(Failure::Usage(
            "`xtask corpus` needs an action: gen or rg".to_owned(),
        ));
    };
    if *action == "rg" {
        return corpus_rg_command(&args[1..]);
    }
    if *action != "gen" {
        return Err(Failure::Usage(format!("unknown corpus action `{action}`")));
    }
    let mut crates = None;
    let mut loc = None;
    let mut fanin = None;
    let mut seed = DEFAULT_SEED;
    let mut out = None;
    let mut flags = args[1..].iter().peekable();
    while let Some(flag) = flags.next() {
        let mut value = |flag: &str| -> Result<String, Failure> {
            flags
                .next()
                .copied()
                .map(str::to_owned)
                .ok_or_else(|| Failure::Usage(format!("`{flag}` needs a value")))
        };
        match *flag {
            "--crates" => crates = Some(parse_count(&value("--crates")?, "--crates")?),
            "--loc" => loc = Some(parse_count(&value("--loc")?, "--loc")?),
            "--fanin" => fanin = Some(parse_count(&value("--fanin")?, "--fanin")?),
            "--seed" => {
                seed = u64::from_str_radix(&value("--seed")?, 16)
                    .map_err(|error| Failure::Usage(format!("`--seed` is hex: {error}")))?;
            }
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            other => return Err(Failure::Usage(format!("unknown corpus flag `{other}`"))),
        }
    }
    let spec = CorpusSpec::new(
        crates.ok_or_else(|| Failure::Usage("`--crates` is required".to_owned()))?,
        loc.ok_or_else(|| Failure::Usage("`--loc` is required".to_owned()))?,
        fanin.ok_or_else(|| Failure::Usage("`--fanin` is required".to_owned()))?,
        seed,
    )
    .map_err(|error| Failure::Run(error.to_string()))?;
    let root = out.unwrap_or_else(|| PathBuf::from(format!("corpora/corpus-{}", spec.crates)));
    let files = generate(&spec);
    write(&files, &root).map_err(|error| Failure::Run(error.to_string()))?;
    println!(
        "corpus gen: {} crates × {} loc × fanin {} → {} ({} files)",
        spec.crates,
        spec.loc,
        spec.fanin,
        root.display(),
        files.len()
    );
    println!("tree key: {}", tree_key(&files));
    Ok(())
}

/// `xtask corpus rg [--out DIR] [--source URL] [--ref REF] [--pin SHA]`:
/// materialize CORPUS-RG (§4.3: "ripgrep at a pinned git revision") at
/// the pinned commit. The fetch runs here, at command level — never in
/// `cargo test` — and the checkout is verified against the pin before the
/// receipt lands.
fn corpus_rg_command(args: &[&str]) -> Result<(), Failure> {
    let mut out = None;
    let mut source = None;
    let mut fetch_ref = None;
    let mut pin = None;
    let mut flags = args.iter();
    while let Some(flag) = flags.next() {
        let mut value = |flag: &str| -> Result<String, Failure> {
            flags
                .next()
                .copied()
                .map(str::to_owned)
                .ok_or_else(|| Failure::Usage(format!("`{flag}` needs a value")))
        };
        match *flag {
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--source" => source = Some(value("--source")?),
            "--ref" => fetch_ref = Some(value("--ref")?),
            "--pin" => pin = Some(value("--pin")?),
            other => return Err(Failure::Usage(format!("unknown corpus rg flag `{other}`"))),
        }
    }
    let mut rg = rg_source();
    if let Some(source) = source {
        rg.url = source;
    }
    if let Some(fetch_ref) = fetch_ref {
        rg.fetch_ref = fetch_ref;
    }
    if let Some(pin) = pin {
        rg.pin = pin;
    }
    let out = out.unwrap_or_else(|| PathBuf::from("corpora/corpus-rg"));
    let materialized = materialize(&rg, &out).map_err(|error| Failure::Run(error.to_string()))?;
    println!(
        "corpus rg: {} @ {} → {} ({} files)",
        rg.url,
        materialized.commit,
        out.display(),
        materialized.files
    );
    println!("tree key: {}", materialized.tree_key);
    // The W44 closure half (§5 Phase P9): the EXACT locked versions ride
    // the real cargo fetch edge into the local registry cache — the same
    // cache the driver's resolution (`decide_registry_source`) and the
    // bounds closure ruling read. A refused fetch (an offline runner, an
    // unreachable index) is an honest not-run recorded in the receipt and
    // reported here; the ruling then names the precise cache boundary —
    // never a neighbor guess, never a fabricated cache entry.
    let fetch = match fetch_registry_closure(&out) {
        Ok(()) => "fetched".to_owned(),
        Err(error) => format!("refused: {error}"),
    };
    if let Err(error) = record_registry_fetch(&out, &fetch) {
        println!("corpus rg: the receipt carries no fetch field: {error}");
    }
    println!("corpus rg: registry closure {fetch}");
    println!("receipt: {}", out.join("smelt-corpus.json").display());
    Ok(())
}

/// `xtask bounds [--check] [--bench NAME]… [--corpus NAME] [--root DIR]
/// [--perf DIR]`: run the cas benches, probe the real §2.1 no-op seam,
/// rule the §4.3 launch verdict, and record `perf/bounds.json`; exit by
/// the `--check` verdict.
/// The parsed `bounds` argv: every flag the command accepts, defaults
/// resolved by the run logic below.
struct BoundsArgs {
    /// `--check`: exit by the bench verdict.
    check: bool,
    /// `--bench NAME…`: the benches to run (all when empty).
    benches: Vec<String>,
    /// `--corpus NAME`: the INV-12 corpus label.
    corpus: Option<String>,
    /// `--root DIR`: the workspace root.
    root: Option<PathBuf>,
    /// `--perf DIR`: where `bounds.json` lands.
    perf: Option<PathBuf>,
    /// The warm-edit probe's flags (§5 W31's corpus-tier row and §5
    /// W39's S1 plugin-path variant).
    warm: WarmProbeArgs,
    /// `--rg-dir DIR`: record a materialized CORPUS-RG's status.
    rg_dir: Option<PathBuf>,
    /// `--cascade`: run the corpus-tier cascade probe.
    cascade: bool,
    /// `--cascade-crates N`: the cascade corpus's crate count.
    cascade_crates: Option<usize>,
    /// `--cascade-warmups N`: discarded warmup cycles (§4.3: 3).
    cascade_warmups: Option<usize>,
    /// `--cascade-reps N`: measured reps (§4.3: 20).
    cascade_reps: Option<usize>,
}

/// The `--warm-*` flags the corpus-tier warm-edit probe reads, grouped so
/// the argv struct stays under its bool budget.
#[derive(Clone)]
struct WarmProbeArgs {
    /// `--warm-edit`: run the corpus-tier warm-edit probe.
    edit: bool,
    /// `--plugin`: run the warm-edit probe's plugin-path variant after
    /// the stock row (§5 W39's S1) — the dylib located through the CLI's
    /// own locator, the plugin-run evidence named in the row.
    plugin: bool,
    /// `--warm-resident`: the warm cycles ride the resident warm path
    /// (§5 W45's S2) — one `BuildSession` over the corpus, the open store
    /// and the live worker pool reused across cycles. The default (flag
    /// absent) rides the one-shot path: the honest BEFORE the W45 plan
    /// line instrumented. The row's INV-12 command records the mode.
    resident: bool,
    /// `--warm-crates N`: the generated corpus's crate count.
    crates: Option<usize>,
    /// `--warm-loc N`: the generated corpus's lines per crate.
    loc: Option<usize>,
    /// `--warm-warmups N`: discarded warmup cycles (§4.3: 3).
    warmups: Option<usize>,
    /// `--warm-reps N`: measured reps (§4.3: 20).
    reps: Option<usize>,
    /// `--warm-corpus-dir DIR`: probe this corpus instead of generating.
    corpus_dir: Option<PathBuf>,
    /// The plugin variant's PRISTINE corpus snapshot, prepared before the
    /// stock probe edits the caller's corpus (§5 W39's S1: both variants
    /// measure the same bytes; the plugin cycles append their own probe
    /// functions, so a post-probe copy would carry duplicate names).
    /// `None` when the corpus is generated fresh instead.
    plugin_corpus_dir: Option<PathBuf>,
}

/// Parse the `bounds` argv: the flag loop only, so the command's run
/// logic stays under its lint line budget.
fn parse_bounds_args(args: &[&str]) -> Result<BoundsArgs, Failure> {
    let mut parsed = BoundsArgs {
        check: false,
        benches: Vec::new(),
        corpus: None,
        root: None,
        perf: None,
        warm: WarmProbeArgs {
            edit: false,
            plugin: false,
            resident: false,
            crates: None,
            loc: None,
            warmups: None,
            reps: None,
            corpus_dir: None,
            plugin_corpus_dir: None,
        },
        rg_dir: None,
        cascade: false,
        cascade_crates: None,
        cascade_warmups: None,
        cascade_reps: None,
    };
    let mut flags = args.iter();
    while let Some(flag) = flags.next() {
        let mut value = |flag: &str| -> Result<String, Failure> {
            flags
                .next()
                .copied()
                .map(str::to_owned)
                .ok_or_else(|| Failure::Usage(format!("`{flag}` needs a value")))
        };
        match *flag {
            "--check" => parsed.check = true,
            "--bench" => parsed.benches.push(value("--bench")?),
            "--corpus" => parsed.corpus = Some(value("--corpus")?),
            "--root" => parsed.root = Some(PathBuf::from(value("--root")?)),
            "--perf" => parsed.perf = Some(PathBuf::from(value("--perf")?)),
            "--warm-edit" => parsed.warm.edit = true,
            "--warm-resident" => parsed.warm.resident = true,
            "--warm-crates" => {
                parsed.warm.crates = Some(parse_count(&value("--warm-crates")?, "--warm-crates")?);
            }
            "--warm-loc" => {
                parsed.warm.loc = Some(parse_count(&value("--warm-loc")?, "--warm-loc")?);
            }
            "--warm-warmups" => {
                parsed.warm.warmups =
                    Some(parse_count(&value("--warm-warmups")?, "--warm-warmups")?);
            }
            "--warm-reps" => {
                parsed.warm.reps = Some(parse_count(&value("--warm-reps")?, "--warm-reps")?);
            }
            "--warm-corpus-dir" => {
                parsed.warm.corpus_dir = Some(PathBuf::from(value("--warm-corpus-dir")?));
            }
            "--plugin" => parsed.warm.plugin = true,
            "--rg-dir" => parsed.rg_dir = Some(PathBuf::from(value("--rg-dir")?)),
            "--cascade" => parsed.cascade = true,
            "--cascade-crates" => {
                parsed.cascade_crates = Some(parse_count(
                    &value("--cascade-crates")?,
                    "--cascade-crates",
                )?);
            }
            "--cascade-warmups" => {
                parsed.cascade_warmups = Some(parse_count(
                    &value("--cascade-warmups")?,
                    "--cascade-warmups",
                )?);
            }
            "--cascade-reps" => {
                parsed.cascade_reps =
                    Some(parse_count(&value("--cascade-reps")?, "--cascade-reps")?);
            }
            other => return Err(Failure::Usage(format!("unknown bounds flag `{other}`"))),
        }
    }
    Ok(parsed)
}

/// `xtask bounds [--check] [--bench NAME]… [--corpus NAME] [--root DIR]
/// [--perf DIR]`: run the cas benches, probe the real §2.1 no-op seam,
/// rule the §4.3 launch verdict, and record `perf/bounds.json`; exit by
/// the `--check` verdict.
fn bounds_command(args: &[&str]) -> Result<(), Failure> {
    let parsed_args = parse_bounds_args(args)?;
    let check = parsed_args.check;
    let benches = parsed_args.benches.clone();
    let corpus = parsed_args.corpus.clone();
    let root_opt = parsed_args.root.clone();
    let perf = parsed_args.perf.clone();
    let rg_dir = parsed_args.rg_dir.clone();
    let root = root_opt.unwrap_or_else(workspace_root);
    let bench_dir = root.join("crates/smelt-cas/benches");
    let names = if benches.is_empty() {
        cas_bench_names(&bench_dir).map_err(|error| Failure::Run(error.to_string()))?
    } else {
        benches
    };
    if names.is_empty() {
        return Err(Failure::Run(format!(
            "no cas benches found under {}",
            bench_dir.display()
        )));
    }
    let rows = run_benches(&root, &names).map_err(|error| Failure::Run(error.to_string()))?;
    for row in &rows {
        match &row.status {
            RowStatus::Pass => println!(
                "bench {}: pass ({} µs) — {}",
                row.bench, row.duration_us, row.command
            ),
            RowStatus::Fail(reason) => println!(
                "bench {}: fail ({} µs) — {}",
                row.bench, row.duration_us, reason
            ),
        }
    }
    let benches_green = rows.iter().all(|row| matches!(row.status, RowStatus::Pass));
    // The W31 launch half: time the real §2.1 no-op seam (§4.3 protocol)
    // and rule the class-gated launch verdict over the recorded rows.
    let probe = match probe_no_op() {
        Ok(reading) => {
            println!(
                "probe: no-op p50 {} µs / p99 {} µs over {} reps ({} warmups discarded) — the §2.1 seam",
                reading.p50_us, reading.p99_us, reading.reps, reading.warmups_discarded
            );
            Some(reading)
        }
        Err(error) => {
            println!("probe: unavailable ({error})");
            None
        }
    };
    let mut context = RunnerContext::detect(&root);
    if let Some(corpus) = corpus {
        context.corpus = corpus;
    }
    // The W31 corpus tier (§5 W31: "every §4.1 row measured on
    // CORPUS-RG/CORPUS-300…"): the warm-edit probe over a real driver
    // build of a materialized corpus, the cascade probe, and the
    // CORPUS-RG status row.
    let corpus_probe = run_corpus_tier(&root, &parsed_args, rg_dir.as_ref())?;
    let launch = launch_section_with_corpus(&root, probe.as_ref(), &corpus_probe, benches_green);
    for note in &launch.corpus_notes {
        println!("corpus note: {note}");
    }
    let report_dir = perf.unwrap_or_else(|| root.join("perf"));
    let report = write_report(&report_dir, &context, &rows, &budget_rows(), &launch)
        .map_err(|error| Failure::Run(error.to_string()))?;
    println!("report: {}", report.display());
    let (honest, planted) = xtask::bounds::oracle_reports();
    println!(
        "oracle: honest violations {} / planted caught {} (drive_bounds, §4.2)",
        honest.violations.len(),
        planted.violations.len()
    );
    if check {
        let verdict = check_rows(&rows);
        println!("check: {}", if verdict == 0 { "clean" } else { "FAILED" });
        if verdict != 0 {
            return Err(Failure::Run("a bench budget breached".to_owned()));
        }
    }
    Ok(())
}

/// The corpus-tier warm-edit probe's command edge (§5 W31): generate (or
/// locate) the corpus, build the driver, run the §4.3 protocol, and
/// record the outcome — a reading, or the honest refusal naming the
/// reran set. The stock variant measures the plugin-free path through a
/// driver copy with no dylib beside it (§5 W39's S1 determinism).
fn run_warm_edit_probe(
    root: &Path,
    probe: &mut xtask::bounds::CorpusProbe,
    warm: &WarmProbeArgs,
) -> Result<(), Failure> {
    let (corpus_root, leaf, leaf_path, label) = if let Some(dir) = &warm.corpus_dir {
        // W49: a receipt-carrying corpus is a materialized CORPUS-RG — the
        // leaf is the root package's bin (the one unit nothing depends on)
        // and the label is the launch-gate corpus's own name. A plain
        // corpus dir keeps the generated-shape leaf (the last member).
        // Both probes share the seam (`warm_edit_probe_target`), so the
        // stock row and the plugin variant row stay the same edit's pair.
        let target = xtask::bounds::warm_edit_probe_target(dir)
            .map_err(|error| Failure::Run(error.to_string()))?;
        (
            target.corpus_root,
            target.leaf,
            target.leaf_path,
            target.label,
        )
    } else {
        let spec = CorpusSpec::new(
            warm.crates.unwrap_or(9),
            warm.loc.unwrap_or(300),
            3,
            DEFAULT_SEED,
        )
        .map_err(|error| Failure::Run(error.to_string()))?;
        let dir = std::env::temp_dir().join(format!("smelt-bounds-warm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write(&generate(&spec), &dir).map_err(|error| Failure::Run(error.to_string()))?;
        let lock = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(&dir)
            .status()
            .map_err(|error| Failure::Run(format!("generate-lockfile: {error}")))?;
        if !lock.success() {
            return Err(Failure::Run(
                "the corpus lockfile did not resolve".to_owned(),
            ));
        }
        let leaf = Package::dag(&spec)
            .last()
            .map(|package| package.name.clone())
            .ok_or_else(|| Failure::Run("the corpus has no leaf".to_owned()))?;
        (dir, leaf, None, format!("CORPUS-{}", spec.crates))
    };
    let driver = ensure_driver(root).map_err(|error| Failure::Run(error.to_string()))?;
    let opts = WarmEditOpts {
        flags: Vec::new(),
        leaf_path,
        resident: warm.resident,
        root: corpus_root,
        leaf,
        driver: Some(driver),
        workers: 1,
        warmups: warm.warmups.unwrap_or(CORPUS_WARMUPS),
        reps: warm.reps.unwrap_or(CORPUS_REPS),
        corpus: label,
        plugin: None,
    };
    match probe_warm_edit(&opts) {
        Ok(reading) => {
            println!(
                "probe: warm edit p50 {} µs / p99 {} µs over {} reps ({} warmups discarded, {} \
                 units rebuilt) — {}",
                reading.p50_us,
                reading.p99_us,
                reading.reps,
                reading.warmups_discarded,
                reading.units_rebuilt,
                reading.command
            );
            probe.warm_edit = Some(reading);
        }
        Err(error) => {
            let note = error.to_string();
            println!("probe: warm edit refused — {note}");
            probe.corpus_notes.push(note);
        }
    }
    Ok(())
}

fn run_warm_edit_plugin_probe(
    root: &Path,
    probe: &mut xtask::bounds::CorpusProbe,
    warm: &WarmProbeArgs,
) -> Result<(), Failure> {
    let (corpus_root, leaf, leaf_path, label) = if let Some(dir) = &warm.plugin_corpus_dir {
        // The pristine snapshot `run_corpus_tier` prepared: the same
        // bytes the stock variant measured, unedited. The shared
        // probe-target seam resolves the SAME leaf the stock row edits —
        // a receipt-carrying snapshot is a materialized CORPUS-RG, and
        // its root package's bin is the one leaf whose warm edit holds
        // INV-04's exactly-one-unit granularity; the generated-shape
        // fallback (the last member's lib) edits a dependent lib there,
        // the cycle rebuilds past its unit, and the §4.3 protocol can
        // never complete.
        let target = xtask::bounds::warm_edit_probe_target(dir)
            .map_err(|error| Failure::Run(error.to_string()))?;
        (
            target.corpus_root,
            target.leaf,
            target.leaf_path,
            target.label,
        )
    } else {
        let (dir, leaf, label) = fresh_plugin_corpus(warm.crates, warm.loc)?;
        (dir, leaf, None, label)
    };
    let driver = ensure_driver(root).map_err(|error| Failure::Run(error.to_string()))?;
    let dylib =
        xtask::bounds::ensure_plugin(root).map_err(|error| Failure::Run(error.to_string()))?;
    println!(
        "probe: plugin dylib {} (the CLI's locator)",
        dylib.display()
    );
    let opts = WarmEditOpts {
        flags: Vec::new(),
        leaf_path,
        resident: warm.resident,
        root: corpus_root,
        leaf,
        driver: Some(driver),
        workers: 1,
        warmups: warm.warmups.unwrap_or(CORPUS_WARMUPS),
        reps: warm.reps.unwrap_or(CORPUS_REPS),
        corpus: label,
        plugin: Some(dylib),
    };
    match probe_warm_edit(&opts) {
        Ok(reading) => {
            println!(
                "probe: warm edit [plugin{}] p50 {} µs / p99 {} µs over {} reps ({} warmups \
                 discarded, {} units rebuilt) — {}{}{}",
                if warm.resident { " resident" } else { "" },
                reading.p50_us,
                reading.p99_us,
                reading.reps,
                reading.warmups_discarded,
                reading.units_rebuilt,
                reading.command,
                reading
                    .evidence
                    .as_deref()
                    .map(|text| format!(" [{text}]"))
                    .unwrap_or_default(),
                reading
                    .forge_coverage
                    .as_deref()
                    .map(|text| format!(" {{{text}}}"))
                    .unwrap_or_default()
            );
            probe.warm_edit_plugin = Some(reading);
        }
        Err(error) => {
            let note = error.to_string();
            println!("probe: warm edit [plugin] refused — {note}");
            probe.corpus_notes.push(note);
        }
    }
    Ok(())
}

/// The plugin variant's fresh generated corpus (§5 W39's S2): the same
/// §4.3 shape the stock probe generates, in its own scratch dir — the
/// probe refuses an already-built corpus, and the plugin path's stores
/// are the plugin path's own. Returns the root, the leaf, and the INV-12
/// corpus label.
fn fresh_plugin_corpus(
    crates: Option<usize>,
    loc: Option<usize>,
) -> Result<(PathBuf, String, String), Failure> {
    let spec = CorpusSpec::new(crates.unwrap_or(9), loc.unwrap_or(300), 3, DEFAULT_SEED)
        .map_err(|error| Failure::Run(error.to_string()))?;
    let dir = std::env::temp_dir().join(format!("smelt-bounds-warm-plugin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    write(&generate(&spec), &dir).map_err(|error| Failure::Run(error.to_string()))?;
    let lock = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()
        .map_err(|error| Failure::Run(format!("generate-lockfile: {error}")))?;
    if !lock.success() {
        return Err(Failure::Run(
            "the corpus lockfile did not resolve".to_owned(),
        ));
    }
    let leaf = Package::dag(&spec)
        .last()
        .map(|package| package.name.clone())
        .ok_or_else(|| Failure::Run("the corpus has no leaf".to_owned()))?;
    Ok((dir, leaf, format!("CORPUS-{}", spec.crates)))
}

/// Recursively copy one directory tree (the plugin variant's fresh corpus
/// dir, copied from the stock probe's so both variants measure the same
/// bytes). Symlinks ride as symlinks (CORPUS-RG's checkout carries one —
/// ripgrep's `HomebrewFormula` link): a `fs::copy` over a directory
/// symlink refuses ("neither a regular file nor a symlink to a regular
/// file"), and the snapshot must match the corpus byte-for-byte, link
/// included.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the copy target creates");
    for entry in std::fs::read_dir(from).expect("the source reads") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        let kind = entry.file_type().expect("the entry type reads");
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_symlink() {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(
                    std::fs::read_link(entry.path()).expect("the link reads"),
                    &target,
                )
                .expect("the symlink recreates");
            }
            #[cfg(not(unix))]
            {
                std::fs::copy(entry.path(), &target).expect("the file copies");
            }
        } else {
            std::fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}

/// The corpus-tier cascade probe's command edge (§4.1's "50-crate
/// cascade" row): generate the plan-shaped corpus, build the driver, run
/// the §4.3 protocol over a root body edit, and record the outcome — a
/// reading, or the honest refusal naming the units that stopped short.
fn run_cascade_probe(
    root: &Path,
    probe: &mut xtask::bounds::CorpusProbe,
    cascade_crates: Option<usize>,
    cascade_warmups: Option<usize>,
    cascade_reps: Option<usize>,
) -> Result<(), Failure> {
    let spec = CorpusSpec::new(cascade_crates.unwrap_or(9), 300, 3, DEFAULT_SEED)
        .map_err(|error| Failure::Run(error.to_string()))?;
    let dir = std::env::temp_dir().join(format!("smelt-bounds-cascade-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    write(&generate(&spec), &dir).map_err(|error| Failure::Run(error.to_string()))?;
    let lock = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()
        .map_err(|error| Failure::Run(format!("generate-lockfile: {error}")))?;
    if !lock.success() {
        return Err(Failure::Run(
            "the corpus lockfile did not resolve".to_owned(),
        ));
    }
    let touched =
        xtask::bounds::corpus_roots(&dir).map_err(|error| Failure::Run(error.to_string()))?;
    if touched.is_empty() {
        return Err(Failure::Run(
            "the corpus names no roots to touch".to_owned(),
        ));
    }
    let driver = ensure_driver(root).map_err(|error| Failure::Run(error.to_string()))?;
    let opts = xtask::bounds::CascadeOpts {
        root: dir,
        touched,
        driver: Some(driver),
        // The sequential schedule: the W09 shared incremental store
        // fatal-errors parallel sessions on this shape (reported drift).
        workers: 1,
        warmups: cascade_warmups.unwrap_or(CORPUS_WARMUPS),
        reps: cascade_reps.unwrap_or(CORPUS_REPS),
        corpus: format!("CORPUS-{}", spec.crates),
    };
    match probe_cascade(&opts) {
        Ok(reading) => {
            println!(
                "probe: cascade p50 {} µs / p99 {} µs over {} reps ({} warmups discarded, {}/{} \
                 units rebuilt) — {}",
                reading.p50_us,
                reading.p99_us,
                reading.reps,
                reading.warmups_discarded,
                reading.units_rebuilt,
                reading.units_total,
                reading.command
            );
            probe.cascade = Some(reading);
        }
        Err(error) => {
            let note = error.to_string();
            println!("probe: cascade refused — {note}");
            probe.corpus_notes.push(note);
        }
    }
    Ok(())
}

/// The W31 corpus tier's command edge (§5 W31: "every §4.1 row measured
/// on CORPUS-RG/CORPUS-300…"): the CORPUS-RG status row, the warm-edit
/// probe, and the cascade probe, assembled into one [`CorpusProbe`] — a
/// probe's honest refusal is a corpus note, never a number.
fn run_corpus_tier(
    root: &Path,
    parsed_args: &BoundsArgs,
    rg_dir: Option<&PathBuf>,
) -> Result<xtask::bounds::CorpusProbe, Failure> {
    let mut corpus_probe = xtask::bounds::CorpusProbe::default();
    if let Some(rg_dir) = rg_dir {
        match rg_status(rg_dir) {
            Ok(status) => {
                println!(
                    "corpus {}: commit {} — warm-edit {} ({})",
                    status.name, status.commit, status.warm_edit, status.reason
                );
                corpus_probe.corpora.push(status);
            }
            Err(error) => return Err(Failure::Run(error.to_string())),
        }
    }
    let mut warm = parsed_args.warm.clone();
    // §5 W39's S1: `--plugin` adds the plugin-path variant row after the
    // stock row. The variant's corpus is a PRISTINE snapshot of the
    // caller's, taken BEFORE the stock probe's cycles edit it (the plugin
    // cycles append their own probe functions; a post-probe copy would
    // carry duplicate names).
    if warm.edit
        && warm.plugin
        && let Some(dir) = &warm.corpus_dir
    {
        let plugin_dir = dir.parent().unwrap_or(dir).join(format!(
            "{}-plugin-path",
            dir.file_name().map_or_else(
                || "corpus".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        ));
        let _ = std::fs::remove_dir_all(&plugin_dir);
        std::fs::create_dir_all(&plugin_dir)
            .map_err(|error| Failure::Run(format!("{}: {error}", plugin_dir.display())))?;
        for entry in std::fs::read_dir(dir).map_err(|error| Failure::Run(error.to_string()))? {
            let entry = entry.map_err(|error| Failure::Run(error.to_string()))?;
            let target = plugin_dir.join(entry.file_name());
            let kind = entry
                .file_type()
                .map_err(|error| Failure::Run(error.to_string()))?;
            if kind.is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                // A symlink (CORPUS-RG's `HomebrewFormula`) rides as a
                // symlink; a regular file copies by content.
                if kind.is_symlink() {
                    #[cfg(unix)]
                    {
                        std::os::unix::fs::symlink(
                            std::fs::read_link(entry.path())
                                .map_err(|error| Failure::Run(error.to_string()))?,
                            &target,
                        )
                        .map_err(|error| Failure::Run(error.to_string()))?;
                    }
                    #[cfg(not(unix))]
                    {
                        std::fs::copy(entry.path(), &target)
                            .map_err(|error| Failure::Run(error.to_string()))?;
                    }
                } else {
                    std::fs::copy(entry.path(), &target)
                        .map_err(|error| Failure::Run(error.to_string()))?;
                }
            }
        }
        warm.plugin_corpus_dir = Some(plugin_dir);
    }
    if warm.edit {
        run_warm_edit_probe(root, &mut corpus_probe, &warm)?;
        // §5 W39's S1: `--plugin` adds the plugin-path variant row after
        // the stock row — the CLI's own locator, the plugin-run evidence
        // named in the row, the stock variant untouched.
        if warm.plugin {
            run_warm_edit_plugin_probe(root, &mut corpus_probe, &warm)?;
        }
    } else if warm.plugin {
        return Err(Failure::Usage(
            "`--plugin` needs `--warm-edit`: the plugin-path variant extends the warm-edit probe"
                .to_owned(),
        ));
    }
    if parsed_args.cascade {
        run_cascade_probe(
            root,
            &mut corpus_probe,
            parsed_args.cascade_crates,
            parsed_args.cascade_warmups,
            parsed_args.cascade_reps,
        )?;
    }
    Ok(corpus_probe)
}

/// One CI gate the local `xtask gate` runner executes: its name, the shell
/// command from `.github/workflows/ci.yml`, and whether the tests leg needs
/// the single-threaded harness env.
struct CiGate {
    name: &'static str,
    command: &'static str,
    test_threads: bool,
}

impl CiGate {
    /// The exact command as a shell line, env prefix included.
    fn display(&self) -> String {
        if self.test_threads {
            format!("RUST_TEST_THREADS=1 {}", self.command)
        } else {
            self.command.to_owned()
        }
    }
}

/// The CI gates in the workflow's order (`.github/workflows/ci.yml`): fmt,
/// clippy pedantic, the allow-attribute scan, then the workspace tests.
const CI_GATES: [CiGate; 4] = [
    CiGate {
        name: "fmt",
        command: "cargo fmt --all -- --check",
        test_threads: false,
    },
    CiGate {
        name: "clippy",
        command: "cargo clippy --workspace --all-targets --all-features -- -D warnings -W clippy::pedantic",
        test_threads: false,
    },
    CiGate {
        name: "scan",
        command: "grep -rnE '#!?\\[(allow|expect)\\(|cfg_attr\\([^)]*_allow\\(' src/ crates/ tests/ benches/ examples/ build.rs 2>/dev/null && exit 1 || true",
        test_threads: false,
    },
    CiGate {
        name: "tests",
        command: "cargo test --workspace --all-features",
        test_threads: true,
    },
];

/// `xtask gate [--skip GATE]... [--keep-going] [--list]`: run the CI gates
/// locally in the workflow's order, printing each gate's heading, command,
/// and exit status; stop at the first failure unless `--keep-going`; exit
/// nonzero naming the failed gates. `--list` prints the gate names and
/// exact commands and exits 0.
fn run_ci_gates(args: &[&str]) -> Result<(), Failure> {
    let mut skip: Vec<&str> = Vec::new();
    let mut list = false;
    let mut keep_going = false;
    let mut flags = args.iter();
    while let Some(flag) = flags.next() {
        match *flag {
            "--list" => list = true,
            "--keep-going" => keep_going = true,
            "--skip" => {
                let name = flags
                    .next()
                    .copied()
                    .ok_or_else(|| Failure::Usage("`--skip` needs a gate name".to_owned()))?;
                if !CI_GATES.iter().any(|gate| gate.name == name) {
                    return Err(Failure::Usage(format!("unknown gate `{name}`")));
                }
                skip.push(name);
            }
            other if other.starts_with('-') => {
                return Err(Failure::Usage(format!("unknown gate flag `{other}`")));
            }
            other => return Err(Failure::Usage(format!("unknown gate `{other}`"))),
        }
    }
    if list {
        println!("CI gates, in order:");
        for gate in &CI_GATES {
            println!("  {}: {}", gate.name, gate.display());
        }
        return Ok(());
    }
    let root = workspace_root();
    let mut failed: Vec<&str> = Vec::new();
    for gate in &CI_GATES {
        if skip.contains(&gate.name) {
            continue;
        }
        println!("=== gate {} ===", gate.name);
        println!("$ {}", gate.display());
        let output = run_ci_gate(gate, &root)?;
        if output.status.success() {
            println!(
                "gate {}: ok (exit {})",
                gate.name,
                output.status.code().unwrap_or(0)
            );
            continue;
        }
        let code = output.status.code().unwrap_or(1);
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !stdout.trim().is_empty() {
            println!("{}", stdout.trim_end());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            eprintln!("{}", stderr.trim_end());
        }
        println!("gate {}: FAILED (exit {code})", gate.name);
        failed.push(gate.name);
        if !keep_going {
            break;
        }
    }
    if !failed.is_empty() {
        return Err(Failure::Run(format!("gates failed: {}", failed.join(", "))));
    }
    println!(
        "gate: green — {} gate(s) passed",
        CI_GATES.len() - skip.len()
    );
    Ok(())
}

/// Run one gate from the workspace root through `sh -c`, so the exact
/// workflow command (including the scan's pipeline) is what executes.
fn run_ci_gate(gate: &CiGate, root: &Path) -> Result<std::process::Output, Failure> {
    let mut command = Command::new("sh");
    command.arg("-c").arg(gate.command).current_dir(root);
    if gate.test_threads {
        command.env("RUST_TEST_THREADS", "1");
    }
    command
        .output()
        .map_err(|error| Failure::Run(format!("gate {}: could not start `sh`: {error}", gate.name)))
}

/// `xtask gate g2|g3|g4`: run the named gate harness — audit the stage
/// registry against the plan's deliverables (§5 W15's three row-M2
/// stages, §5 W20's two row-M3 stages, §5 W25's two row-M4 stages), run
/// each stage's real `cargo test` edge, and answer the plan's acceptance.
/// Any other invocation (`--skip`, `--keep-going`, `--list`, no action)
/// runs the local CI gates.
fn gate_command(args: &[&str]) -> Result<(), Failure> {
    if !matches!(args.first().copied(), Some("g2" | "g3" | "g4")) {
        return run_ci_gates(args);
    }
    let Some(action) = args.first() else {
        return Err(Failure::Usage(
            "`xtask gate` needs an action: g2, g3, or g4".to_owned(),
        ));
    };
    if let Some(unexpected) = args[1..].first() {
        return Err(Failure::Usage(format!("unknown gate flag `{unexpected}`")));
    }
    let (table, audit, audit_line, citation) = match *action {
        "g2" => (
            STAGES.as_slice(),
            audit_stages(&STAGES),
            "audit: the registry is the plan's three G2 stages",
            "gate g2: green — the row-M2 acceptance holds (§5 W15)",
        ),
        "g3" => (
            G3_STAGES.as_slice(),
            audit_g3_stages(&G3_STAGES),
            "audit: the registry is the plan's two G3 stages",
            "gate g3: green — the row-M3 acceptance holds (§5 W20)",
        ),
        "g4" => (
            G4_STAGES.as_slice(),
            audit_g4_stages(&G4_STAGES),
            "audit: the registry is the plan's two G4 stages",
            "gate g4: green — the row-M4 cross-host byte-identity acceptance holds (§5 W25)",
        ),
        other => return Err(Failure::Usage(format!("unknown gate action `{other}`"))),
    };
    match &audit {
        StageAudit::Clean => println!("{audit_line}"),
        StageAudit::Findings(findings) => {
            for finding in findings {
                println!("audit finding: {finding}");
            }
        }
    }
    println!("stages (the plan's deliverables, in plan order):");
    print!("{}", render_stages(table));
    let rows = run_stages(&workspace_root(), table)
        .map_err(|(command, error)| Failure::Run(format!("{command}: {error}")))?;
    for row in &rows {
        println!(
            "stage {}: {} ({:.1?}) — {}",
            row.id,
            if row.passed { "green" } else { "FAILED" },
            std::time::Duration::from_micros(row.duration_us),
            row.command
        );
    }
    if let Err(failures) = gate_verdict(&audit, &rows) {
        for failure in &failures {
            eprintln!("gate {action}: {failure}");
        }
        return Err(Failure::Run("the gate is red".to_owned()));
    }
    println!("{citation}");
    Ok(())
}

/// The workspace root, from the crate this binary was built from: xtask is
/// a workspace-rooted tool (§5 W02: "`crates/xtask` (workspace member)").
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// A required decimal count.
fn parse_count(text: &str, flag: &str) -> Result<usize, Failure> {
    text.parse::<usize>()
        .map_err(|error| Failure::Usage(format!("`{flag}` is a decimal count: {error}")))
}

/// The command surface.
/// `xtask trace <FILE> [--json]`: read a `smelt.trace.v1` file back and
/// summarise it (W97).
fn trace_command(args: &[&str]) -> Result<(), Failure> {
    let mut json = false;
    let mut file: Option<PathBuf> = None;
    for arg in args {
        match *arg {
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(Failure::Usage(format!("unknown trace flag `{other}`")));
            }
            other if file.is_none() => file = Some(PathBuf::from(other)),
            other => return Err(Failure::Usage(format!("unexpected argument `{other}`"))),
        }
    }
    let Some(path) = file else {
        return Err(Failure::Usage(
            "usage: xtask trace <FILE> [--json]".to_owned(),
        ));
    };
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().map_or(path.clone(), |cwd| cwd.join(&path))
    };
    let answer = trace::run(&path, json).map_err(Failure::Run)?;
    print!("{answer}");
    Ok(())
}

fn usage() -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "xtask — SMELT-CORE's workspace task runner (docs/ARCHITECTURE.md §4.3, §5 W02)"
    );
    let _ = writeln!(
        text,
        "commands: corpus gen|rg, bounds [--check] [--plugin], gate [--skip GATE]... [--keep-going] [--list] | gate g2|g3|g4, ref-kit, perf, trace"
    );
    let _ = writeln!(text, "  trace <FILE> [--json]");
    let _ = writeln!(
        text,
        "      read a smelt.trace.v1 file (SMELT_TRACE=<path> at build time) and summarise its units, phase rows and runs"
    );
    let _ = writeln!(
        text,
        "  perf [--only ROW]... [--report FILE] [--strict] [--dry-run]"
    );
    let _ = writeln!(
        text,
        "      measure the CLI perf rows (scripts/perf-measure.py) then gate them against perf/baselines.json (scripts/perf-ratchet.py); prints both tools' output and exits with the ratchet's status; --dry-run prints the exact commands without running them"
    );
    let _ = writeln!(
        text,
        "  corpus gen --crates N --loc L --fanin F [--seed HEX] [--out DIR]"
    );
    let _ = writeln!(
        text,
        "      generate a §4.3 corpus: layered DAG, plain libs, byte-for-byte reproducible"
    );
    let _ = writeln!(
        text,
        "  corpus rg [--out DIR] [--source URL] [--ref REF] [--pin SHA]"
    );
    let _ = writeln!(
        text,
        "      materialize CORPUS-RG: ripgrep at the pinned revision, through the real git edge"
    );
    let _ = writeln!(
        text,
        "  bounds [--check] [--bench NAME]… [--corpus NAME] [--root DIR] [--perf DIR] \
         [--warm-edit] [--plugin] [--warm-resident] [--warm-crates N] [--warm-loc N] [--warm-warmups N] [--warm-reps N] \
         [--warm-corpus-dir DIR] [--rg-dir DIR] [--cascade] [--cascade-crates N] [--cascade-warmups N] [--cascade-reps N]"
    );
    let _ = writeln!(
        text,
        "      run the cas benches, probe the real no-op seam, record {PERF_JSON} with the INV-12 tuple, the measured µs rows, the §4.3 launch verdict, and the W31 checklist; --warm-edit runs the corpus-tier warm-edit probe, --plugin adds the plugin-path variant (§5 W39 S1, the dylib through the CLI's locator, the plugin-run evidence required), --cascade the cascade probe, --rg-dir records a materialized CORPUS-RG; exit nonzero on a budget breach"
    );
    let _ = writeln!(
        text,
        "  ref-kit [--root DIR] [--out DIR] [--crates N] [--loc N] [--warmups N] [--reps N] [--no-benches]"
    );
    let _ = writeln!(
        text,
        "      the one-command measurement kit (§5 W39): the full §4.3 battery — benches, no-op probe, warm-edit both variants on the plan's corpus, cascade, gate g4, the FE-boundary poll row — the runner class detected (REF-MAC only on the reference macOS arm64 host), the bundle at perf/ref-kit.json with the INV-12 tuple per leg; on a Mac run it plain: cargo run -p xtask -- ref-kit --out perf"
    );
    let _ = writeln!(
        text,
        "  gate [--skip fmt|clippy|scan|tests]... [--keep-going] [--list]"
    );
    let _ = writeln!(
        text,
        "      run the CI gates locally in workflow order (fmt, clippy, the allow-attribute scan, tests with RUST_TEST_THREADS=1), printing each heading, command, and exit status; stops at the first failure unless --keep-going, then exits nonzero naming the failed gates; --list prints the gate names and exact commands"
    );
    let _ = writeln!(text, "  gate g2 | gate g3 | gate g4");
    let _ = writeln!(
        text,
        "      run a row gate harness: g2 runs the §5 W15 row-M2 stages \
         (identity, fallback, why); g3 runs the §5 W20 row-M3 stages \
         (run-build, hot-edit); g4 runs the §5 W25 row-M4 stages \
         (cross-checkout, normalization) — exit nonzero on any red stage"
    );
    text
}
