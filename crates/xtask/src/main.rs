//! The `xtask` binary: the argv edge of the §4.3 task runner (§5 W02,
//! §5 W15, §5 W20, §5 W25, §5 W31). `corpus gen` writes a §4.3 corpus;
//! `bounds [--check]` runs the cas benches, probes the real no-op seam,
//! and records `perf/bounds.json` with the INV-12 tuple, the measured µs
//! rows, the §4.3 launch verdict, and the W31 checklist; `gate g2`,
//! `gate g3`, and `gate g4` run the row-M2 (§5 W15), row-M3 (§5 W20), and
//! row-M4 (§5 W25) gate harnesses and answer the plan's acceptances. All
//! logic lives in the `xtask` library so the acceptance tests drive the
//! same surface both ways.
//!
//! Exit codes follow the CLI contract's shape (§2.1): `0` success, `1`
//! command failure, `2` usage error.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use xtask::bounds::{
    PERF_JSON, RowStatus, RunnerContext, budget_rows, cas_bench_names, check_rows, launch_section,
    probe_no_op, run_benches, write_report,
};
use xtask::corpus::{CorpusSpec, generate, tree_key, write};
use xtask::gate::{
    G3_STAGES, G4_STAGES, STAGES, StageAudit, audit_g3_stages, audit_g4_stages, audit_stages,
    gate_verdict, render_stages, run_stages,
};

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
    }
}

/// How a dispatch can fail: usage mistakes exit 2, run failures exit 1.
enum Failure {
    /// The argv does not fit the command surface.
    Usage(String),
    /// The command ran and failed; the message names the context.
    Run(String),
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
        "--help" | "-h" => {
            print!("{}", usage());
            Ok(())
        }
        other => Err(Failure::Usage(format!("unknown command `{other}`"))),
    }
}

/// `xtask corpus gen --crates N --loc L --fanin F [--seed S] [--out DIR]`:
/// generate the §4.3 corpus, write it, report the tree key.
fn corpus_command(args: &[&str]) -> Result<(), Failure> {
    let Some(action) = args.first() else {
        return Err(Failure::Usage(
            "`xtask corpus` needs an action: gen".to_owned(),
        ));
    };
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

/// `xtask bounds [--check] [--bench NAME]… [--corpus NAME] [--root DIR]
/// [--perf DIR]`: run the cas benches, probe the real §2.1 no-op seam,
/// rule the §4.3 launch verdict, and record `perf/bounds.json`; exit by
/// the `--check` verdict.
fn bounds_command(args: &[&str]) -> Result<(), Failure> {
    let mut check = false;
    let mut benches = Vec::new();
    let mut corpus = None;
    let mut root = None;
    let mut perf = None;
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
            "--check" => check = true,
            "--bench" => benches.push(value("--bench")?),
            "--corpus" => corpus = Some(value("--corpus")?),
            "--root" => root = Some(PathBuf::from(value("--root")?)),
            "--perf" => perf = Some(PathBuf::from(value("--perf")?)),
            other => return Err(Failure::Usage(format!("unknown bounds flag `{other}`"))),
        }
    }
    let root = root.unwrap_or_else(workspace_root);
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
    let launch = launch_section(&root, probe.as_ref(), benches_green);
    println!(
        "launch: {} on {} (§4.3: the G6 claim requires REF-MAC)",
        launch.verdict, launch.runner_class
    );
    for row in &launch.checklist {
        match row.state.reason() {
            Some(reason) => println!("checklist: {} — {} ({reason})", row.name, row.state.label()),
            None => println!("checklist: {} — {}", row.name, row.state.label()),
        }
    }
    let mut context = RunnerContext::detect(&root);
    if let Some(corpus) = corpus {
        context.corpus = corpus;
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

/// `xtask gate g2|g3|g4`: run the named gate harness — audit the stage
/// registry against the plan's deliverables (§5 W15's three row-M2
/// stages, §5 W20's two row-M3 stages, §5 W25's two row-M4 stages), run
/// each stage's real `cargo test` edge, and answer the plan's acceptance.
fn gate_command(args: &[&str]) -> Result<(), Failure> {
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
fn usage() -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "xtask — SMELT-CORE's workspace task runner (docs/ARCHITECTURE.md §4.3, §5 W02)"
    );
    let _ = writeln!(
        text,
        "commands: corpus gen, bounds [--check], gate g2|g3|g4"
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
        "  bounds [--check] [--bench NAME]… [--corpus NAME] [--root DIR] [--perf DIR]"
    );
    let _ = writeln!(
        text,
        "      run the cas benches, probe the real no-op seam, record {PERF_JSON} with the INV-12 tuple, the measured µs rows, the §4.3 launch verdict, and the W31 checklist; exit nonzero on a budget breach"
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
