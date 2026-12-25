//! W39 acceptance (`docs/ARCHITECTURE.md` §5, Phase P8) — the warm-edit
//! measurement scale-up, quoted from the plan order:
//!
//! > "W39 · Warm-edit measurement scale-up · M · xtask: record the §4.1
//! >  warm-edit row on CORPUS-50 (not only CORPUS-9-DEV) and a plugin-path
//! >  variant (probe_warm_edit currently plugin: None); measure POLL_TICK
//! >  (sched.rs:88, 2 ms) against the FE-boundary commit latency before
//! >  changing it. REF-MAC/D-09/cross-host numbers stay not-run: prepare a
//! >  one-command measurement kit for the maintainer's Mac, claim nothing
//! >  (§0, INV-12)."
//!
//! The real seams this file exercises: the built `xtask` binary parses
//! argv and runs `bounds --warm-edit --plugin` end to end (the plugin
//! variant loads the dylib through the CLI's locator and drives the real
//! two-phase warm cycle — FE plugin attempt + CG stock re-invocation);
//! the driver's real worker processes compile the corpus; the recorded
//! row's INV-12 tuple names the plugin path; and the plugin's own records
//! in the corpus's fallbacks store prove the plugin actually ran — a
//! plugin:None row relabeled "plugin" is forbidden (§5 W39's S1 evidence
//! clause). The granularity refusal and the kit's runner-class detection
//! are pinned at the library and pure-function seams the binary drives.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Key, Metric, RunnerClass, Store, Tag};
use xtask::bounds::{
    CORPUS_WARMUPS, CorpusProbe, CorpusReading, WarmEditOpts, ensure_driver,
    launch_section_with_corpus, plugin_ran_evidence, probe_warm_edit, report_json,
};
use xtask::corpus::{CorpusSpec, Package, generate, write};
use xtask::refkit::{RefKitOpts, bundle_json, run_ref_kit, runner_class_of};

/// The plan's own seed (main.rs's `DEFAULT_SEED`, the bytes of SMELT).
const PLAN_SEED: u64 = 0x0053_4D45_4C54;

/// A generated corpus sized for the sandbox (the §4.3 shape at dev scale;
/// the INV-12 tuple names the real size — the CORPUS-50 scale-up itself
/// runs at command level, `xtask bounds --warm-edit --warm-crates 50
/// --warm-loc 10000`, and its rows are recorded in docs/STATUS.md).
fn warm_corpus(dir: &Path) -> Vec<String> {
    let spec = CorpusSpec::new(9, 300, 3, PLAN_SEED).expect("the spec is valid");
    let files = generate(&spec);
    write(&files, dir).expect("the corpus writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the corpus lockfile resolves");
    Package::dag(&spec)
        .into_iter()
        .map(|package| package.name)
        .collect::<Vec<_>>()
}

/// The poll-tick fixture (W72): a corpus sized so each front-end's
/// `.rmeta` sits stable on disk while its session is still in codegen —
/// at least one poll-boundary commit is observed before the harvest on
/// any runner. The sandbox corpus (9 × 300 LOC) was fast enough on Apple
/// Silicon that every FE session finished and harvested before the first
/// 2 ms tick (`PollLatencyRow { samples: 0, harvest_commits: 9 }`), a
/// harness gap rather than a perf gate.
fn poll_corpus(dir: &Path) -> Vec<String> {
    let spec = CorpusSpec::new(4, 4_000, 2, PLAN_SEED).expect("the spec is valid");
    let files = generate(&spec);
    write(&files, dir).expect("the corpus writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the corpus lockfile resolves");
    Package::dag(&spec)
        .into_iter()
        .map(|package| package.name)
        .collect::<Vec<_>>()
}

/// The workspace root: the driver binary and the plugin dylib land there.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-xtask-w39-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// Invoke the real `xtask` binary: argv, working directory, the honest
/// stdout/stderr/exit triple.
fn xtask_cli(dir: &Path, args: &[&str]) -> (String, String, std::process::ExitStatus) {
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("the xtask binary starts");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status,
    )
}

/// The acceptance, part (a) — the first failing test of the cycle,
/// quoting the plan line: `xtask bounds --warm-edit --plugin` records a
/// row whose INV-12 tuple names the plugin path, the stock row stays, and
/// the corpus's fallbacks store carries the plugin's own records for the
/// edited leaf — the evidence that the plugin actually ran on the warm
/// cycle (§5 W39 S1: "a plugin:None row relabeled `plugin` is forbidden").
#[test]
fn a_plugin_warm_edit_row_records_evidence_the_plugin_ran() {
    let dir = scratch("plugin-row");
    let members = warm_corpus(&dir);
    let leaf = members.last().expect("the corpus has a leaf").clone();
    let perf = scratch("plugin-row-perf");

    // The real seam: the xtask binary, its argv parsed, the plugin dylib
    // located through the CLI's locator, the corpus probed both ways.
    let (stdout, stderr, status) = xtask_cli(
        &workspace_root(),
        &[
            "bounds",
            "--warm-edit",
            "--plugin",
            "--warm-corpus-dir",
            dir.to_str().expect("the corpus path is UTF-8"),
            "--warm-warmups",
            "1",
            "--warm-reps",
            "2",
            "--perf",
            perf.to_str().expect("the perf path is UTF-8"),
        ],
    );
    assert!(
        status.success(),
        "bounds --warm-edit --plugin exits 0: {stderr}\n{stdout}"
    );

    // The report carries BOTH rows (the stock row stays; the plugin row
    // names the dylib path in its INV-12 command).
    let json = fs::read_to_string(perf.join("bounds.json")).expect("the report reads");
    assert!(
        json.contains("\"variant\": \"stock\""),
        "the stock row is recorded: {json}"
    );
    assert!(
        json.contains("\"variant\": \"plugin\""),
        "the plugin row is recorded: {json}"
    );
    assert!(
        json.contains("libsmelt_codegen"),
        "the plugin row's INV-12 command names the dylib: {json}"
    );

    // The plugin-run evidence, checked at the store the plugin wrote —
    // the PRISTINE snapshot's (`<dir>-plugin-path`, where the plugin
    // variant ran; the stock probe measured the caller's own dir).
    let plugin_dir = dir.parent().unwrap_or(&dir).join(format!(
        "{}-plugin-path",
        dir.file_name().map_or_else(
            || "corpus".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
    ));
    let evidence =
        plugin_ran_evidence(&plugin_dir, &leaf).expect("the plugin's records are present");
    assert!(
        evidence.kinds.contains(&"fallback"),
        "the plugin's fallback record for {leaf} is present: {evidence:?}"
    );
    assert!(
        evidence.kinds.contains(&"identity")
            || evidence.kinds.contains(&"selection")
            || evidence.kinds.contains(&"ingot-index"),
        "the plugin's own records for {leaf} are present: {evidence:?}"
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&perf);
}

/// The acceptance, part (b) — the §4.3 warmup rule and INV-04's teeth at
/// the report level: a granularity breach refuses to record (the probe's
/// error is a corpus note), and the rendered report carries NO warm-edit
/// measurement row for the refused reading — never a breach as a number.
#[test]
fn a_granularity_breach_refuses_to_record_a_number() {
    let dir = scratch("breach");
    let members = warm_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let opts = WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: false,
        root: dir.clone(),
        leaf: members.first().expect("the corpus has a root").clone(),
        driver: Some(driver),
        workers: 1,
        warmups: 0,
        reps: 1,
        corpus: "CORPUS-9-DEV".to_owned(),
        plugin: None,
    };
    // The planted control: a root edit rebuilds the whole cascade — the
    // probe refuses with the rebuilt set named.
    let error = probe_warm_edit(&opts).expect_err("a root edit is not a warm edit");
    assert!(
        error.to_string().contains("rebuilt"),
        "the refusal names the granularity breach: {error}"
    );

    // The report level: the refusal is a corpus note, and the warm-edit
    // row stays unmeasured — the breach never became a number.
    let probe = CorpusProbe {
        warm_edit: None,
        warm_edit_plugin: None,
        cascade: None,
        corpora: Vec::new(),
        corpus_notes: vec![error.to_string()],
    };
    let launch = launch_section_with_corpus(&workspace_root(), None, &probe, true);
    let warm = launch
        .measurements
        .iter()
        .find(|row| row.metric == Metric::WarmEdit.label())
        .expect("the warm row lists");
    assert_eq!(
        warm.measured_us, None,
        "a refused reading records no number"
    );
    assert!(
        launch
            .corpus_notes
            .iter()
            .any(|note| note.contains("rebuilt")),
        "the refusal is the note: {:?}",
        launch.corpus_notes
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The acceptance, part (c) — the evidence check's own teeth: a store
/// without the plugin's records refuses (a stock build's store carries no
/// `plugin_fallback_key` record), so a relabeled plugin:None row cannot
/// exist.
#[test]
fn the_evidence_check_refuses_a_store_without_plugin_records() {
    let dir = scratch("evidence");
    fs::create_dir_all(dir.join("target/smelt")).expect("the store dir lays out");
    // A stock build's records store: no plugin has ever written here.
    let mut store = FileStore::create(&dir.join("target/smelt/fallbacks.cas"))
        .expect("the records store creates");
    store
        .insert(
            Key::of(b"a stock-side record"),
            Tag::Certificate.pack(false),
            b"not the plugin's",
        )
        .expect("the stock-side record stores");
    store.commit().expect("the store commits");

    let error = plugin_ran_evidence(&dir, "c000").expect_err("no plugin records, no plugin row");
    assert!(
        error.to_string().contains("plugin"),
        "the refusal names the missing plugin evidence: {error}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The acceptance, part (d) — the kit's runner-class detection: REF-MAC
/// is the reference macOS arm64 host's, detected — never claimed from a
/// dev-class sandbox — and the kit's bundle records the class it ran as.
#[test]
fn the_ref_kit_detects_the_runner_class_and_names_the_mac_command() {
    // The detection is a pure function of the host: the reference class
    // only on the reference host.
    assert_eq!(
        runner_class_of("macos", "aarch64"),
        RunnerClass::RefMac,
        "the reference Mac detects REF-MAC"
    );
    assert_eq!(
        runner_class_of("linux", "x86_64"),
        RunnerClass::DevSandbox,
        "the sandbox detects DEV-SANDBOX"
    );
    assert_eq!(
        runner_class_of("macos", "x86_64"),
        RunnerClass::DevSandbox,
        "a non-reference Mac is still a dev-class runner for the launch gate"
    );

    // The kit's end-to-end proof: the battery runs (the benches leg
    // skipped — its real `cargo bench` edge is the maintainer battery's),
    // the bundle lands, and its INV-12 header records the class this host
    // detects with the one Mac command — never a claim above it.
    let dir = scratch("kit");
    let opts = RefKitOpts {
        root: workspace_root(),
        out: dir.join("perf"),
        crates: 3,
        loc: 300,
        warmups: 0,
        reps: 1,
        benches: false,
    };
    let report = run_ref_kit(&opts).expect("the kit runs end to end on this runner");
    assert_eq!(
        report.runner_class,
        runner_class_of(std::env::consts::OS, std::env::consts::ARCH).label(),
        "the kit claims the class it detected, nothing more"
    );
    assert_eq!(
        report.mac_command,
        "cargo run -p xtask -- ref-kit --out perf"
    );
    let warm_legs: Vec<&xtask::refkit::RefKitLeg> = report
        .legs
        .iter()
        .filter(|leg| leg.name.contains("warm-edit"))
        .collect();
    assert_eq!(
        warm_legs.len(),
        2,
        "both warm-edit variants ran: {:?}",
        warm_legs
            .iter()
            .map(|leg| (&leg.name, &leg.status))
            .collect::<Vec<_>>()
    );
    let plugin_leg = warm_legs
        .iter()
        .find(|leg| leg.name.contains("plugin"))
        .expect("the plugin leg ran");
    assert_eq!(
        plugin_leg.status.label(),
        "green",
        "the plugin leg: {plugin_leg:?}"
    );
    assert!(
        plugin_leg.command.contains("libsmelt_codegen"),
        "the plugin leg's INV-12 command names the dylib: {plugin_leg:?}"
    );
    let bundle =
        fs::read_to_string(dir.join("perf").join("ref-kit.json")).expect("the bundle writes");
    let class = runner_class_of(std::env::consts::OS, std::env::consts::ARCH).label();
    assert!(
        bundle.contains(&format!("\"runner_class\": \"{class}\"")),
        "the bundle records the detected class: {bundle}"
    );
    assert!(
        bundle.contains("ref-kit"),
        "the bundle is the kit's: {bundle}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The acceptance, part (e) — the `POLL_TICK` measurement (§5 W39 S3): the
/// FE-boundary commit latency rides every build's trace, the poll row's
/// p50/p99 summarize the mid-flight commits, and the content-key
/// stability control (the W38 torn-metadata fix) stays green — the audit
/// is clean over the same build that measured the cadence. W72: the
/// harness fixture is sized so at least one poll-boundary commit is
/// guaranteed before the comparison — the sandbox corpus was small enough
/// that every front-end completed and harvested before the first tick on
/// Apple Silicon (`samples: 0, harvest_commits: 9`), a harness gap rather
/// than a perf gate.
#[test]
fn the_poll_tick_row_records_the_fe_boundary_latency() {
    let dir = scratch("poll");
    let members = poll_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let request = smelt_driver::BuildRequest {
        root: dir.clone(),
        workers: 2,
        driver: Some(driver),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let report = smelt_driver::run_build(&request).expect("the corpus builds cold");
    let audit = report.trace.audit();
    assert!(
        audit.violations.is_empty(),
        "the stability control stays green (zero edge-rule violations): {:?}",
        audit.violations
    );
    let row = smelt_driver::poll_latency_row(&report.trace)
        .expect("a two-phase cold build commits metadata mid-flight");
    println!(
        "W39 poll row (dev-class context): {row:?}; corpus {} crates x 4000 LOC",
        members.len()
    );
    assert!(
        row.samples > 0,
        "the mid-flight commits carry the cadence's latency: {row:?}"
    );
    assert!(
        row.p50_us > 0 && row.p99_us >= row.p50_us,
        "the poll row summarizes honestly: {row:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The §4.1 warm-edit row through the real CLI edge without the plugin
/// flag — the default surface stays the stock path (the recorded variant
/// is `stock`, and no plugin row appears without `--plugin`).
#[test]
fn the_bounds_command_records_the_stock_row_by_default() {
    let dir = scratch("both-rows");
    let members = warm_corpus(&dir);
    assert_eq!(members.len(), 9, "the dev corpus shapes");
    let perf = scratch("both-rows-perf");
    let (stdout, stderr, status) = xtask_cli(
        &workspace_root(),
        &[
            "bounds",
            "--warm-edit",
            "--warm-corpus-dir",
            dir.to_str().expect("the corpus path is UTF-8"),
            "--warm-warmups",
            "1",
            "--warm-reps",
            "2",
            "--perf",
            perf.to_str().expect("the perf path is UTF-8"),
        ],
    );
    assert!(
        status.success(),
        "bounds --warm-edit exits 0: {stderr}\n{stdout}"
    );
    let json = fs::read_to_string(perf.join("bounds.json")).expect("the report reads");
    assert!(
        json.contains("CORPUS-9"),
        "the INV-12 corpus label rides the row: {json}"
    );
    assert!(
        json.contains("\"variant\": \"stock\""),
        "the stock variant is the recorded default: {json}"
    );
    assert!(
        !json.contains("\"variant\": \"plugin\""),
        "no plugin row without the flag: {json}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&perf);
}

/// The kit's corpus legs refuse honestly when the plugin dylib cannot be
/// built — never a fabricated leg. The refusal names the locator's step.
#[test]
fn a_missing_plugin_dylib_refuses_the_plugin_row() {
    let dir = scratch("no-plugin");
    let members = warm_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    // The planted control: a plugin path that does not exist — the FE
    // attempt fails without a recorded fallback (INV-01), the build
    // refuses, and the probe records the refusal, never a row.
    let opts = WarmEditOpts {
        flags: Vec::new(),
        leaf_path: None,
        resident: false,
        root: dir.clone(),
        leaf: members.last().expect("the corpus has a leaf").clone(),
        driver: Some(driver),
        workers: 1,
        warmups: 0,
        reps: 1,
        corpus: "CORPUS-9-DEV".to_owned(),
        plugin: Some(dir.join("no-such-dylib.so")),
    };
    let error = probe_warm_edit(&opts).expect_err("a missing dylib is not a plugin row");
    assert!(
        error.to_string().contains("failed to compile"),
        "the attempt refuses with the unit named — an unrecorded failure is never \
         honored (INV-01): {error}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The renderer's stability: two renders of the same launch section are
/// byte-identical with the new corpus-rows section present (INV-03), and
/// the reading's evidence renders.
#[test]
fn the_report_renders_the_corpus_rows_byte_identically() {
    let reading = CorpusReading {
        corpus: "CORPUS-50".to_owned(),
        p50_us: 1_400_000,
        p99_us: 1_900_000,
        reps: 20,
        warmups_discarded: CORPUS_WARMUPS,
        units_rebuilt: 1,
        units_total: 50,
        warmup_anomalies: 0,
        variant: "plugin",
        evidence: Some(
            "plugin ran: fallback+identity records for c049 in target/smelt/fallbacks.cas"
                .to_owned(),
        ),
        command: "xtask bounds --warm-edit --plugin --corpus CORPUS-50 --workers 1 \
                  --plugin-dylib target/debug/libsmelt_codegen.so"
            .to_owned(),
        phases: Vec::new(),
        poll: None,
        cycles: Vec::new(),
        resident: false,
        forge_coverage: None,
    };
    let probe = CorpusProbe {
        warm_edit: None,
        warm_edit_plugin: Some(reading),
        cascade: None,
        corpora: Vec::new(),
        corpus_notes: Vec::new(),
    };
    let launch = launch_section_with_corpus(Path::new("/nonexistent"), None, &probe, true);
    let context = xtask::bounds::RunnerContext::detect(Path::new("/nonexistent"));
    let json = report_json(&context, &[], &xtask::bounds::budget_rows(), &launch);
    assert!(
        json.contains("\"variant\": \"plugin\""),
        "the corpus-rows section renders the variant: {json}"
    );
    assert!(
        json.contains("--plugin-dylib"),
        "the INV-12 command names the dylib: {json}"
    );
    assert!(
        json.contains("plugin ran: fallback+identity records"),
        "the evidence renders: {json}"
    );
    let again = report_json(&context, &[], &xtask::bounds::budget_rows(), &launch);
    assert_eq!(json, again, "INV-03: two renders are byte-identical");
}

/// The bundle renderer's stability: the kit's JSON is deterministic too
/// (INV-03), and a not-run leg renders its reason.
#[test]
fn the_bundle_renders_deterministically() {
    use xtask::refkit::{LegStatus, RefKitLeg, RefKitReport};
    let report = RefKitReport {
        runner_class: "DEV-SANDBOX",
        commit: "424650c4a0a7aebb50f6ee20d918699ce025d433".to_owned(),
        corpus: "CORPUS-50".to_owned(),
        legs: vec![
            RefKitLeg {
                name: "no-op probe".to_owned(),
                command: "xtask ref-kit (probe_no_op: the §2.1 no-op seam)".to_owned(),
                status: LegStatus::Green,
                detail: "no-op p50 3 µs / p99 7 µs over 20 reps (3 warmups discarded)".to_owned(),
            },
            RefKitLeg {
                name: "REF-MAC rows".to_owned(),
                command: "none".to_owned(),
                status: LegStatus::NotRun,
                detail: "the reference class is detected, never claimed (§0)".to_owned(),
            },
        ],
        mac_command: xtask::refkit::MAC_COMMAND,
    };
    let json = bundle_json(&report);
    assert!(json.contains("\"runner_class\": \"DEV-SANDBOX\""));
    assert!(json.contains("not-run"));
    assert!(json.contains("cargo run -p xtask -- ref-kit --out perf"));
    assert_eq!(
        json,
        bundle_json(&report),
        "INV-03: two renders are byte-identical"
    );
}

/// A stock-built store carries no plugin evidence — the refusal is the
/// evidence check's teeth at the seam a relabeled row would ride.
#[test]
fn a_plugin_row_without_evidence_refuses() {
    // The evidence check runs against the corpus's own store; a corpus
    // whose build never attempted the plugin (stock stores only) refuses
    // the evidence check — cold-build the corpus through the stock
    // driver copy so the stores exist but carry no plugin records.
    let dir = scratch("stock-stores");
    let members = warm_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let stock = xtask::bounds::stock_driver_copy(&driver).expect("the copy");
    let request = smelt_driver::BuildRequest {
        root: dir.clone(),
        workers: 1,
        driver: Some(stock),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    smelt_driver::run_build(&request).expect("the stock cold build primes the stores");
    let leaf = members.last().expect("the corpus has a leaf").clone();
    let error = plugin_ran_evidence(&dir, &leaf)
        .expect_err("a stock-built store carries no plugin evidence");
    assert!(
        error.to_string().contains("plugin"),
        "the refusal names the missing evidence: {error}"
    );
    let _ = fs::remove_dir_all(&dir);
}
