//! W31 slice (b) acceptance (`docs/ARCHITECTURE.md` §5, Phase P6) — the
//! corpus-tier cascade row, the second §4.1 row W31's deliverable names
//! ("every §4.1 row measured on CORPUS-RG/CORPUS-300"). These drive the
//! same library surface `xtask bounds --cascade` runs (the binary is the
//! argv edge only).
//!
//! §4.1, the row the probe measures, quoted:
//!
//! > "| 50-crate cascade | — | — | — | **~5–8 ms** *(derived)* | 50×1.5 ms
//! >  FE / 14 cores, CG overlapped |"
//!
//! §1.4's build lifecycle names the shape: one root body edit reaches the
//! whole unit DAG, and the cascade's wall is what the row records. INV-12
//! rides the reading (commit, runner class, corpus, command); the plan's
//! budget is a REF-class derived target a dev runner records, never
//! claims. Unlike the warm-edit row, the cascade is reaching by
//! definition — every unit reruns — so the row measures the driver's
//! full-DAG rebuild without depending on the W09 fold's convergence.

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
    CascadeOpts, ChecklistState, CorpusProbe, RunnerContext, budget_rows, corpus_roots,
    ensure_driver, launch_section_with_corpus, planted_ready_checklist, probe_cascade, report_json,
};
use xtask::corpus::{CorpusSpec, Package, generate, write};

/// A small buildable stand-in for the cascade corpus: the same generator,
/// a three-layer DAG. The plan's cascade corpus is CORPUS-50 at fanin 3;
/// the shape is identical and the INV-12 tuple says so.
fn cascade_corpus(dir: &Path) -> Vec<String> {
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
        "smelt-xtask-w31-cascade-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

#[test]
fn the_cascade_probe_measures_the_full_dag_rebuild() {
    let dir = scratch("probe");
    let members = cascade_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let roots = corpus_roots(&dir).expect("the roots derive");
    assert_eq!(roots, members[..3], "the fanin-3 corpus roots at layer 0");
    let opts = CascadeOpts {
        root: dir.clone(),
        touched: roots,
        driver: Some(driver),
        // The sequential schedule (see the warm-edit test: the W09
        // shared incremental store fatal-errors parallel sessions on this
        // shape — the reported drift).
        workers: 1,
        warmups: 0,
        reps: 1,
        corpus: "CORPUS-9-DEV".to_owned(),
    };
    let reading = probe_cascade(&opts).expect("the cascade tier measures");
    // §4.3 protocol shape: measured reps, p50 and p99, warmups discarded.
    assert_eq!(reading.reps, 1, "the requested measured reps");
    assert_eq!(reading.warmups_discarded, 0);
    assert!(reading.p50_us > 0, "a real cascade takes time: {reading:?}");
    assert!(
        reading.p99_us >= reading.p50_us,
        "p99 bounds p50: {reading:?}"
    );
    // The cascade's own granularity: one root body edit reaches every
    // unit — the full-DAG rebuild is the row's measurement surface.
    assert_eq!(
        reading.units_rebuilt, reading.units_total,
        "a root edit rebuilds the whole DAG"
    );
    assert!(reading.units_total == members.len(), "every unit counted");
    // INV-12: the reading carries its corpus label and command.
    assert_eq!(reading.corpus, "CORPUS-9-DEV");
    assert!(
        reading.command.contains("--cascade") && reading.command.contains("CORPUS-9-DEV"),
        "the command names the row: {}",
        reading.command
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_cascade_probe_rejects_a_partial_cascade() {
    // The planted control: driving the probe at the DAG's leaf rebuilds
    // exactly the leaf, not the DAG — the probe must refuse to record
    // that as a cascade reading.
    let dir = scratch("planted");
    let members = cascade_corpus(&dir);
    let driver = ensure_driver(&workspace_root()).expect("the driver builds");
    let opts = CascadeOpts {
        root: dir.clone(),
        touched: vec![members.last().expect("the corpus has a leaf").clone()],
        driver: Some(driver),
        workers: 1,
        warmups: 0,
        reps: 1,
        corpus: "CORPUS-9-DEV".to_owned(),
    };
    let error = probe_cascade(&opts).expect_err("a leaf edit is not a cascade");
    assert!(
        error.to_string().contains("cascade"),
        "the refusal names the cascade breach: {error}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn launch_section_carries_the_measured_cascade_row() {
    let root = scratch("section");
    fs::create_dir_all(root.join(".github/workflows")).expect("fixture root lays out");
    fs::write(
        root.join(".github/workflows/release.yml"),
        b"name: release\n",
    )
    .expect("workflow writes");
    let reading = xtask::bounds::CorpusReading {
        corpus: "CORPUS-9-DEV".to_owned(),
        p50_us: 40_000_000,
        p99_us: 42_000_000,
        reps: 20,
        warmups_discarded: 3,
        units_rebuilt: 9,
        units_total: 9,
        warmup_anomalies: 0,
        variant: "stock",
        evidence: None,
        command: "xtask bounds --cascade --corpus CORPUS-9-DEV".to_owned(),
        phases: Vec::new(),
        poll: None,
        cycles: Vec::new(),
        resident: false,
        forge_coverage: None,
    };
    let corpus = CorpusProbe {
        cascade: Some(reading),
        corpora: Vec::new(),
        corpus_notes: Vec::new(),
        warm_edit: None,
        warm_edit_plugin: None,
    };
    let launch = launch_section_with_corpus(&root, None, &corpus, true);
    let cascade = launch
        .measurements
        .iter()
        .find(|row| row.metric == Metric::Cascade50.label())
        .expect("the cascade row lists");
    assert_eq!(
        cascade.measured_us,
        Some(40_000_000),
        "the row records the reading"
    );
    assert_eq!(cascade.p99_us, Some(42_000_000), "§4.3: p99 rides along");
    // The §4.1 8 ms budget is a REF-class derived target: a dev-class real
    // cascade is far past it, and the row says so honestly (the row names
    // no §4.2 hard gate — the blaze limit is what it crossed) — the class
    // verdict stays withheld either way.
    assert_eq!(cascade.status, "over");
    assert_eq!(
        cascade.hard_gate_us, None,
        "the cascade row names no hard gate"
    );
    assert_eq!(
        launch.verdict, "pending-ref-mac",
        "INV-12: dev gates nothing"
    );
    let state = |name: &str| -> ChecklistState {
        launch
            .checklist
            .iter()
            .find(|row| row.name == name)
            .map_or_else(|| panic!("row {name} missing"), |row| row.state.clone())
    };
    assert!(matches!(
        state("cascade row (corpus tier)"),
        ChecklistState::Ready
    ));
    let planted = planted_ready_checklist();
    assert_eq!(
        planted.len(),
        launch.checklist.len(),
        "the forged list mirrors the honest rows"
    );
    // The report renders the cascade note (units rebuilt over total).
    let context = RunnerContext::detect(&root);
    let json = report_json(&context, &[], &budget_rows(), &launch);
    assert!(
        json.contains("9/9"),
        "the cascade carries its shape: {json}"
    );
    let again = report_json(&context, &[], &budget_rows(), &launch);
    assert_eq!(json, again, "INV-03: two renders are byte-identical");
    let _ = fs::remove_dir_all(&root);
}
