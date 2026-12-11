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
use xtask::corpus::{CorpusSpec, Package, generate, materialize, rg_source, tree_key, write};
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
    /// `--warm-edit`: run the corpus-tier warm-edit probe.
    warm_edit: bool,
    /// `--warm-crates N`: the generated corpus's crate count.
    warm_crates: Option<usize>,
    /// `--warm-loc N`: the generated corpus's lines per crate.
    warm_loc: Option<usize>,
    /// `--warm-warmups N`: discarded warmup cycles (§4.3: 3).
    warm_warmups: Option<usize>,
    /// `--warm-reps N`: measured reps (§4.3: 20).
    warm_reps: Option<usize>,
    /// `--warm-corpus-dir DIR`: probe this corpus instead of generating.
    warm_corpus_dir: Option<PathBuf>,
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

/// Parse the `bounds` argv: the flag loop only, so the command's run
/// logic stays under its lint line budget.
fn parse_bounds_args(args: &[&str]) -> Result<BoundsArgs, Failure> {
    let mut parsed = BoundsArgs {
        check: false,
        benches: Vec::new(),
        corpus: None,
        root: None,
        perf: None,
        warm_edit: false,
        warm_crates: None,
        warm_loc: None,
        warm_warmups: None,
        warm_reps: None,
        warm_corpus_dir: None,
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
            "--warm-edit" => parsed.warm_edit = true,
            "--warm-crates" => {
                parsed.warm_crates = Some(parse_count(&value("--warm-crates")?, "--warm-crates")?);
            }
            "--warm-loc" => {
                parsed.warm_loc = Some(parse_count(&value("--warm-loc")?, "--warm-loc")?);
            }
            "--warm-warmups" => {
                parsed.warm_warmups =
                    Some(parse_count(&value("--warm-warmups")?, "--warm-warmups")?);
            }
            "--warm-reps" => {
                parsed.warm_reps = Some(parse_count(&value("--warm-reps")?, "--warm-reps")?);
            }
            "--warm-corpus-dir" => {
                parsed.warm_corpus_dir = Some(PathBuf::from(value("--warm-corpus-dir")?));
            }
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
    let warm_edit = parsed_args.warm_edit;
    let cascade = parsed_args.cascade;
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
    let corpus_probe = run_corpus_tier(&root, warm_edit, cascade, rg_dir.as_ref(), &parsed_args)?;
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

/// The corpus-tier warm-edit probe's command edge: generate (or locate)
/// the corpus, build the driver, run the §4.3 protocol, and record the
/// outcome — a reading, or the honest refusal naming the reran set.
fn run_warm_edit_probe(
    root: &Path,
    probe: &mut xtask::bounds::CorpusProbe,
    warm_crates: Option<usize>,
    warm_loc: Option<usize>,
    warm_warmups: Option<usize>,
    warm_reps: Option<usize>,
    warm_corpus_dir: Option<PathBuf>,
) -> Result<(), Failure> {
    let (corpus_root, leaf, label) = if let Some(dir) = warm_corpus_dir {
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).map_err(|error| {
            Failure::Run(format!("{}: {error}", dir.join("Cargo.toml").display()))
        })?;
        let members = xtask::corpus::workspace_members(&manifest);
        let leaf = members
            .last()
            .cloned()
            .ok_or_else(|| Failure::Run("the corpus names no workspace members".to_owned()))?;
        let label = format!("CORPUS-{}", members.len());
        (dir, leaf, label)
    } else {
        let spec = CorpusSpec::new(
            warm_crates.unwrap_or(9),
            warm_loc.unwrap_or(300),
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
        (dir, leaf, format!("CORPUS-{}", spec.crates))
    };
    let driver = ensure_driver(root).map_err(|error| Failure::Run(error.to_string()))?;
    let opts = WarmEditOpts {
        root: corpus_root,
        leaf,
        driver: Some(driver),
        workers: 1,
        warmups: warm_warmups.unwrap_or(CORPUS_WARMUPS),
        reps: warm_reps.unwrap_or(CORPUS_REPS),
        corpus: label,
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
    warm_edit: bool,
    cascade: bool,
    rg_dir: Option<&PathBuf>,
    parsed_args: &BoundsArgs,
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
    if warm_edit {
        run_warm_edit_probe(
            root,
            &mut corpus_probe,
            parsed_args.warm_crates,
            parsed_args.warm_loc,
            parsed_args.warm_warmups,
            parsed_args.warm_reps,
            parsed_args.warm_corpus_dir.clone(),
        )?;
    }
    if cascade {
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
        "commands: corpus gen|rg, bounds [--check], gate g2|g3|g4"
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
         [--warm-edit] [--warm-crates N] [--warm-loc N] [--warm-warmups N] [--warm-reps N] \
         [--warm-corpus-dir DIR] [--rg-dir DIR] [--cascade] [--cascade-crates N] [--cascade-warmups N] [--cascade-reps N]"
    );
    let _ = writeln!(
        text,
        "      run the cas benches, probe the real no-op seam, record {PERF_JSON} with the INV-12 tuple, the measured µs rows, the §4.3 launch verdict, and the W31 checklist; --warm-edit runs the corpus-tier warm-edit probe, --cascade the cascade probe, --rg-dir records a materialized CORPUS-RG; exit nonzero on a budget breach"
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
