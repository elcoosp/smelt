//! W31 slice (a) acceptance (`docs/ARCHITECTURE.md` §5, Phase P6) — the
//! corpus-tier warm-edit row and the §4.3 CORPUS-RG corpus support. These
//! drive the same library surface `xtask bounds --warm-edit` and
//! `xtask corpus rg` run (the binary is the argv edge only).
//!
//! §5 order W31, quoted:
//!
//! > "Deliverables: every §4.1 row measured on CORPUS-RG/CORPUS-300 at
//! >  REF-MAC within ±10%; … Acceptance: … warm edit ≤2 ms typical on
//! >  CORPUS-RG."
//!
//! §4.3, the corpus the row names and the protocol the probe follows:
//!
//! > "`CORPUS-RG`: ripgrep at a pinned git revision; the launch warm-edit
//! >  gate corpus (real-world leaf edit)."
//! > "3 warmup runs discarded; 20 measured reps; report p50 and p99."
//!
//! INV-04 pins the edit granularity at unit level ("a behaviour edit
//! changes exactly the reaching roots"): a leaf body edit rebuilds exactly
//! the leaf, and the probe's planted control rejects an edit that
//! rebuilds past it. INV-12 rides every reading: commit, runner class,
//! corpus, command. The real ripgrep fetch runs at command level
//! (`xtask corpus rg`), never in `cargo test`.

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

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::Metric;
use xtask::bounds::{
    ChecklistState, CorpusProbe, CorpusReading, CorpusStatus, RunnerContext, WarmEditOpts,
    budget_rows, corpus_external_closure, ensure_driver, launch_section,
    launch_section_with_corpus, planted_ready_checklist, probe_warm_edit, report_json,
};
use xtask::corpus::{CorpusSpec, Package, SourceRef, generate, materialize, rg_source, write};

/// A small buildable stand-in for the plan's warm-edit corpus: the same
/// generator, a three-layer DAG, sized so the real rustc workers finish
/// in seconds. The §4.3 shape (leaf edit, layered DAG) is identical; only
/// the scale differs from CORPUS-50, and the INV-12 tuple says so.
fn warm_corpus(dir: &Path) -> Vec<String> {
    let spec = CorpusSpec::new(9, 300, 3, 0x0053_4D45_4C54).expect("the spec is valid");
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

/// The workspace target dir: the driver binary lands there when built.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-xtask-w31-warm-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// A local git fixture standing in for the pinned remote: the materializer
/// runs the same real `git` edge against a path URL, so the pin/checkout/
/// verify mechanics are exercised without a network fetch.
fn git_fixture(dir: &Path) -> String {
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "smelt")
            .env("GIT_AUTHOR_EMAIL", "smelt@localhost")
            .env("GIT_COMMITTER_NAME", "smelt")
            .env("GIT_COMMITTER_EMAIL", "smelt@localhost")
            .status()
            .expect("git spawns");
        assert!(status.success(), "git {args:?} failed");
    };
    fs::create_dir_all(dir).expect("the fixture dir creates");
    run(&["init", "-q", "-b", "main"]);
    fs::write(dir.join("lib.rs"), b"pub fn first() -> u64 { 1; }\n")
        .expect("the first tree writes");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "first"]);
    let resolved = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .expect("the pin resolves");
    let pin = String::from_utf8_lossy(&resolved.stdout).trim().to_owned();
    run(&["tag", "v0.1"]);
    fs::write(dir.join("lib.rs"), b"pub fn second() -> u64 { 2; }\n")
        .expect("the second tree writes");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "second"]);
    pin
}

#[test]
fn the_probe_records_a_warm_cycle_that_reruns_only_the_leaf() {
    // §4.3 protocol shape over the real driver: warmups discarded, then
    // measured reps — and INV-04's granularity ("a behaviour edit changes
    // exactly the reaching roots") asserted on every measured cycle. The
    // warm path is reuse-clean: a leaf body edit rebuilds exactly the leaf,
    // the layered dependents reuse, and the probe records the row (Ok) with
    // `units_rebuilt == 1`.
    //
    // Earlier the probe refused here — the W09 fold transient made a
    // non-reaching sibling rebuild on a non-deterministic rlib (the
    // rlib-content verify in `reuse_is_clean` failed though the read-list was
    // clean). The reuse decision now keys on the read-list (§3.6 INV-01: a
    // value is valid by its key _or_ its read-list) and checks the rlib's
    // existence, so the spurious same-layer red is gone and the row records.
    let dir = scratch("probe");
    let members = warm_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let opts = WarmEditOpts {
        root: dir.clone(),
        leaf: members.last().expect("the corpus has a leaf").clone(),
        driver: Some(driver),
        workers: 1,
        warmups: 1,
        reps: 2,
        corpus: "CORPUS-9-DEV".to_owned(),
    };
    let reading = probe_warm_edit(&opts).expect("the warm path is reuse-clean: the row records");
    assert_eq!(
        reading.units_rebuilt, 1,
        "INV-04: only the leaf rebuilds, the layered dependents reuse"
    );
    assert!(
        reading.command.contains("--warm-edit"),
        "INV-12: the reading carries its command"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_probe_rejects_an_edit_that_rebuilds_past_the_leaf() {
    // The planted control: driving the probe at the DAG's root rebuilds
    // the whole cascade, and the probe must refuse to record that as a
    // warm-edit reading — INV-04's teeth at unit granularity.
    let dir = scratch("planted");
    let members = warm_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let opts = WarmEditOpts {
        root: dir.clone(),
        leaf: members.first().expect("the corpus has a root").clone(),
        driver: Some(driver),
        workers: 1,
        warmups: 0,
        reps: 1,
        corpus: "CORPUS-9-DEV".to_owned(),
    };
    let error = probe_warm_edit(&opts).expect_err("a root edit is not a warm edit");
    assert!(
        error.to_string().contains("rebuilt"),
        "the refusal names the granularity breach: {error}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_reuse_clean_warm_path_measures_the_row() {
    // The measurement path, proven end to end on the seam: a corpus whose
    // warm cycles rerun exactly the leaf (the linear chain, the shape the
    // W09 fold transient does not touch once steady) measures, carries the
    // §4.3 protocol fields, the INV-04 granularity, and the INV-12 tuple.
    let dir = scratch("chain");
    let spec = CorpusSpec::new(3, 300, 1, 0x0053_4D45_4C54).expect("the spec is valid");
    let files = generate(&spec);
    write(&files, &dir).expect("the corpus writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the corpus lockfile resolves");
    // Steady the stores: the probe's cold build is the first cycle, and
    // the plan's warmup rule discards the fold transient the W09 store
    // shows on the first post-edit generations.
    let members: Vec<String> = Package::dag(&spec)
        .into_iter()
        .map(|package| package.name)
        .collect();
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let opts = WarmEditOpts {
        root: dir.clone(),
        leaf: members.last().expect("the corpus has a leaf").clone(),
        driver: Some(driver),
        workers: 1,
        warmups: 4,
        reps: 2,
        corpus: "CORPUS-3-CHAIN".to_owned(),
    };
    // The measurement path, proven end to end on the seam: a corpus whose
    // warm cycles rerun exactly the leaf (the linear chain, the shape the
    // incremental store holds steady once warm) measures, carries the
    // §4.3 protocol fields, the INV-04 granularity, and the INV-12 tuple.
    //
    // The W09 fold-transient refusal that earlier protected this row is
    // resolved: the row records (Ok), never the tolerated Err. The same-layer
    // granularity is asserted directly — `units_rebuilt == 1`, the leaf alone.
    let reading =
        probe_warm_edit(&opts).expect("the warm-edit row records: the fold transient is resolved");
    assert_eq!(reading.reps, 2, "the requested measured reps");
    assert_eq!(reading.warmups_discarded, 4, "§4.3: warmups discarded");
    assert!(
        reading.p50_us > 0,
        "a real warm build takes time: {reading:?}"
    );
    assert!(
        reading.p99_us >= reading.p50_us,
        "p99 bounds p50: {reading:?}"
    );
    assert_eq!(reading.units_rebuilt, 1, "INV-04: only the leaf rebuilds");
    assert_eq!(reading.corpus, "CORPUS-3-CHAIN");
    assert!(reading.command.contains("--warm-edit"), "INV-12 command");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_fanin_three_leaf_edit_rebuilds_exactly_the_leaf() {
    // The §4.1 warm-edit guarantee at corpus scale (§4.3: "the warm-edit
    // corpus (edit one leaf body)"): a layered fanin-3 DAG's true leaf — the
    // highest-layer crate nothing depends on — rebuilds exactly itself on a
    // body edit, and the layered dependents reuse. The same-layer granularity
    // INV-04 pins holds at fanin 3, not only the linear chain. This is the
    // launch-gate row the `--warm-edit` probe records.
    let dir = scratch("fanin3");
    let spec = CorpusSpec::new(9, 300, 3, 0x0053_4D45_4C54).expect("the spec is valid");
    let files = generate(&spec);
    write(&files, &dir).expect("the corpus writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the corpus lockfile resolves");
    let members: Vec<String> = Package::dag(&spec)
        .into_iter()
        .map(|package| package.name)
        .collect();
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let opts = WarmEditOpts {
        root: dir.clone(),
        leaf: members.last().expect("the corpus has a leaf").clone(),
        driver: Some(driver),
        workers: 1,
        warmups: 4,
        reps: 2,
        corpus: "CORPUS-9-FANIN-3".to_owned(),
    };
    let reading = probe_warm_edit(&opts).expect("the fanin-3 warm-edit row records");
    assert_eq!(
        reading.units_rebuilt, 1,
        "INV-04 at fanin 3: only the leaf rebuilds, the layered dependents reuse"
    );
    assert_eq!(reading.corpus, "CORPUS-9-FANIN-3");
    assert!(reading.command.contains("--warm-edit"), "INV-12 command");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_lock_with_a_registry_closure_is_ruled_not_runnable() {
    // The §4.3 CORPUS-RG is ripgrep's real workspace: its lockfile carries
    // a crates.io closure the driver does not vendor, so the row rules
    // not-run instead of pretending. A generated corpus has no sources —
    // runnable.
    let rg_lock = "\n[[package]]\nname = \"regex\"\nversion = \"1.11.1\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    assert!(
        corpus_external_closure(rg_lock).is_some(),
        "a registry closure rules the row not runnable"
    );
    let generated_lock = "\n[[package]]\nname = \"c000\"\nversion = \"0.1.0\"\n";
    assert_eq!(corpus_external_closure(generated_lock), None);
}

#[test]
fn a_source_materializes_at_the_pinned_revision() {
    let dir = scratch("materialize-source");
    let pin = git_fixture(&dir);
    let out = scratch("materialize-out");
    let source = SourceRef {
        url: dir.to_string_lossy().into_owned(),
        fetch_ref: "refs/tags/v0.1".to_owned(),
        pin: pin.clone(),
    };
    let materialized = materialize(&source, &out).expect("the pinned revision materializes");
    assert_eq!(
        materialized.commit, pin,
        "the checkout is the pinned commit, not HEAD"
    );
    assert!(materialized.files > 0, "the tree walks");
    // The pin is honored: the working tree carries the first commit's
    // content, not main's second commit.
    let lib = fs::read_to_string(out.join("lib.rs")).expect("the checkout reads");
    assert!(
        lib.contains("first"),
        "the pinned revision is checked out, not the branch tip: {lib}"
    );
    // The receipt lands beside the tree for the harness to read.
    assert!(
        out.join("smelt-corpus.json").is_file(),
        "the receipt writes"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn a_pin_outside_the_source_is_refused() {
    let dir = scratch("materialize-bad");
    git_fixture(&dir);
    let out = scratch("materialize-bad-out");
    let source = SourceRef {
        url: dir.to_string_lossy().into_owned(),
        fetch_ref: "refs/tags/v0.1".to_owned(),
        pin: "0123456789abcdef0123456789abcdef01234567".to_owned(),
    };
    let error = materialize(&source, &out).expect_err("an unknown pin is refused");
    assert!(
        error.to_string().contains("pin"),
        "the refusal names the pin: {error}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn the_rg_corpus_source_is_the_pinned_ripgrep_revision() {
    // §4.3: "ripgrep at a pinned git revision". The pin is the peeled
    // commit of the real 14.1.1 tag; the fetch rides the tag ref because
    // a depth-1 fetch by raw sha is not universally served.
    let source = rg_source();
    assert_eq!(source.url, "https://github.com/BurntSushi/ripgrep");
    assert_eq!(source.fetch_ref, "refs/tags/14.1.1");
    assert_eq!(source.pin, "4649aa9700619f94cf9c66876e9549d83420e16c");
}

#[test]
fn launch_section_carries_the_measured_warm_edit_row_and_the_corpus_rows() {
    let root = scratch("section");
    // The checklist's fixture probes: the release workflow and demos.
    fs::create_dir_all(root.join(".github/workflows")).expect("fixture root lays out");
    fs::write(
        root.join(".github/workflows/release.yml"),
        b"name: release\n",
    )
    .expect("workflow writes");
    let reading = CorpusReading {
        corpus: "CORPUS-9-DEV".to_owned(),
        p50_us: 900_000,
        p99_us: 1_100_000,
        reps: 20,
        warmups_discarded: 3,
        units_rebuilt: 1,
        units_total: 9,
        warmup_anomalies: 0,
        command: "xtask bounds --warm-edit --corpus CORPUS-9-DEV".to_owned(),
    };
    let corpus = CorpusProbe {
        warm_edit: Some(reading),
        cascade: None,
        corpora: Vec::new(),
        corpus_notes: Vec::new(),
    };
    let launch = launch_section_with_corpus(&root, None, &corpus, true);
    let warm = launch
        .measurements
        .iter()
        .find(|row| row.metric == Metric::WarmEdit.label())
        .expect("the warm row lists");
    assert_eq!(
        warm.measured_us,
        Some(900_000),
        "the row records the reading"
    );
    assert_eq!(warm.p99_us, Some(1_100_000), "§4.3: p99 rides along");
    // The §4.2 hard gate is a REF-class budget: a dev-class real build is
    // far past it, and the row says so honestly — it gates nothing here
    // (the class verdict stays withheld).
    assert_eq!(warm.status, "gate");
    assert_eq!(
        launch.verdict, "pending-ref-mac",
        "INV-12: dev gates nothing"
    );
    // The corpus-tier checklist rows exist and the forged list mirrors
    // them.
    let state = |name: &str| -> ChecklistState {
        launch
            .checklist
            .iter()
            .find(|row| row.name == name)
            .map_or_else(|| panic!("row {name} missing"), |row| row.state.clone())
    };
    assert!(matches!(
        state("warm-edit row (corpus tier)"),
        ChecklistState::Ready
    ));
    assert!(matches!(
        state("CORPUS-RG materialized"),
        ChecklistState::NotRun(_)
    ));
    let planted = planted_ready_checklist();
    assert_eq!(
        planted.len(),
        launch.checklist.len(),
        "the forged list mirrors the honest rows"
    );
    // The default surface stays honest: no corpus readings, the rows say so.
    let bare = launch_section(&root, None, true);
    let bare_warm = bare
        .measurements
        .iter()
        .find(|row| row.metric == Metric::WarmEdit.label())
        .expect("the warm row lists");
    assert_eq!(
        bare_warm.status, "unmeasured",
        "no reading is recorded as such"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_report_renders_a_materialized_corpus_status() {
    let root = scratch("report");
    let status = CorpusStatus {
        name: "CORPUS-RG".to_owned(),
        commit: "4649aa9700619f94cf9c66876e9549d83420e16c".to_owned(),
        tree_key: "0f0e0d0c".to_owned(),
        warm_edit: "not-run",
        reason: "the workspace carries a registry closure the driver does not vendor",
    };
    let corpus = CorpusProbe {
        warm_edit: None,
        cascade: None,
        corpora: vec![status],
        corpus_notes: Vec::new(),
    };
    let launch = launch_section_with_corpus(&root, None, &corpus, true);
    let context = RunnerContext::detect(&root);
    let json = report_json(&context, &[], &budget_rows(), &launch);
    assert!(json.contains("\"corpora\""), "the corpora section renders");
    assert!(json.contains("CORPUS-RG"), "the plan's corpus name");
    assert!(
        json.contains("not-run"),
        "the warm-edit row is honest about rg"
    );
    let again = report_json(&context, &[], &budget_rows(), &launch);
    assert_eq!(json, again, "INV-03: two renders are byte-identical");
    let _ = fs::remove_dir_all(&root);
}
