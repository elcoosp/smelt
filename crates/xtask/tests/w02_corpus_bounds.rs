//! W02 acceptance (`docs/ARCHITECTURE.md` §5, Phase P0):
//!
//! > "Deliverables: `crates/xtask` (workspace member) with `corpus gen`
//! >  (§4.3 params, deterministic seed) and `bounds [--check]` writing
//! >  `perf/bounds.json` with INV-12 tuples; `CORPUS-50`/`CORPUS-300`
//! >  generation reproducible byte-for-byte.
//! >  Acceptance: `cargo run -p xtask -- corpus gen --crates 50 --loc
//! >  10000 --fanin 3` twice ⇒ identical trees; `bounds --check` runs the
//! >  cas benches and records them.
//! >  Control: planted non-determinism in gen ⇒ tree-hash mismatch test."
//!
//! §4.3 pins the corpus shape the generator must honor:
//!
//! > "`CORPUS-50`: … 50 lib crates, layered DAG, ~500 kLOC total, no
//! >  proc-macros; the warm-edit corpus (edit one leaf body)."
//!
//! The byte-for-byte gate runs here through the real `xtask` binary with
//! the §4.3 numbers, twice, into two trees: identical tree keys, identical
//! bytes. The core-level tests pin the same property against the pure
//! generator, the planted control, the INV-12 recording, and the §4.3
//! `--check` verdict semantics.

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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use xtask::bounds::{
    BenchRow, RowStatus, RunnerContext, cas_bench_names, check_rows, launch_section, report_json,
};
use xtask::corpus::{CorpusSpec, Package, generate, planted_nondeterminism, tree_key, write};

const XTASK_BIN: &str = env!("CARGO_BIN_EXE_xtask");

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("xtask-w02-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn run_xtask(args: &[&str], cwd: &Path) -> (String, String, Option<i32>) {
    let out = Command::new(XTASK_BIN)
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("the xtask binary spawns");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

fn walk(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    walk_under(dir, dir)
}

/// Every file under `dir`, keyed relative to `root` — the whole tree, not
/// per-directory fragments.
fn walk_under(dir: &Path, root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir).expect("the tree lists") {
        let entry = entry.expect("the entry reads");
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk_under(&path, root));
        } else {
            let relative = path
                .strip_prefix(root)
                .expect("the walk stays under its root")
                .to_path_buf();
            files.insert(relative, std::fs::read(&path).expect("the file reads"));
        }
    }
    files
}

/// The §4.3 acceptance, verbatim: the plan's own numbers, the real binary,
/// twice, and the trees must be byte-for-byte identical.
#[test]
fn corpus_gen_twice_is_byte_for_byte_identical() {
    let dir_a = scratch("gen-a");
    let dir_b = scratch("gen-b");
    let args = [
        "corpus", "gen", "--crates", "50", "--loc", "10000", "--fanin", "3", "--out", ".",
    ];
    let (out_a, _, code_a) = run_xtask(&args, &dir_a);
    let (out_b, _, code_b) = run_xtask(&args, &dir_b);
    assert_eq!(code_a, Some(0), "the first generation succeeds: {out_a}");
    assert_eq!(code_b, Some(0), "the second generation succeeds: {out_b}");

    let tree_a = walk(&dir_a);
    let tree_b = walk(&dir_b);
    assert_eq!(
        tree_a, tree_b,
        "two generations are byte-for-byte identical"
    );
    assert_eq!(tree_key(&tree_a), tree_key(&tree_b), "the tree keys agree");

    // §4.3's shape: 50 lib crates, no proc-macros, ~500 kLOC total.
    let manifests = tree_a
        .keys()
        .filter(|path| path.ends_with("Cargo.toml") && path.components().count() == 2)
        .count();
    assert_eq!(manifests, 50, "one package manifest per crate");
    let loc: usize = tree_a
        .iter()
        .filter(|(path, _)| path.extension().is_some_and(|ext| ext == "rs"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).lines().count())
        .sum();
    assert_eq!(loc, 50 * 10_000, "the corpus carries the requested LOC");
    let (_, key_line) = out_a
        .lines()
        .find(|line| line.starts_with("tree key: "))
        .map(|line| (true, line.to_owned()))
        .expect("the report names its tree key");
    assert_eq!(
        key_line.trim_start_matches("tree key: "),
        format!("{}", tree_key(&tree_a)),
        "the printed key is the tree's key"
    );
}

/// §4.3: "50 lib crates, layered DAG, ~500 kLOC total, no proc-macros" —
/// the DAG is layered (a crate only reaches the layer before it) and no
/// package declares a proc-macro.
#[test]
fn the_corpus_is_a_layered_dag_without_proc_macros() {
    let spec = CorpusSpec::new(23, 40, 3, 7).expect("the spec is valid");
    let packages = Package::dag(&spec);
    assert_eq!(packages.len(), 23);
    let layers: Vec<usize> = packages.iter().map(|package| package.layer).collect();
    let mut sorted = layers.clone();
    sorted.sort_unstable();
    assert_eq!(layers, sorted, "packages are listed in layer order");
    for package in &packages {
        assert!(
            package.deps.len() <= spec.fanin,
            "{} stays within the fan-in budget: {:?}",
            package.name,
            package.deps
        );
        for dep in &package.deps {
            let dep_layer = packages
                .iter()
                .find(|candidate| &candidate.name == dep)
                .expect("every dependency is a package")
                .layer;
            assert_eq!(
                dep_layer + 1,
                package.layer,
                "{} reaches only the layer before it",
                package.name
            );
        }
    }
    let layer_zero_deps: usize = packages
        .iter()
        .filter(|package| package.layer == 0)
        .map(|package| package.deps.len())
        .sum();
    assert_eq!(layer_zero_deps, 0, "the first layer roots the DAG");

    let files = generate(&spec);
    let proc_macros = files
        .values()
        .filter(|bytes| {
            let text = String::from_utf8_lossy(bytes);
            text.contains("proc-macro") || text.contains("proc_macro")
        })
        .count();
    assert_eq!(proc_macros, 0, "no generated file mentions proc-macros");
}

/// The pure generator is deterministic: two calls, one spec, one tree —
/// and the same content through the real filesystem edge re-hashes to the
/// same key (INV-03 at corpus scale).
#[test]
fn generation_is_deterministic_through_the_disk_edge() {
    let spec = CorpusSpec::new(7, 44, 2, 11).expect("the spec is valid");
    let first = generate(&spec);
    let second = generate(&spec);
    assert_eq!(first, second, "two in-memory generations agree");
    let key = tree_key(&first);

    let dir = scratch("disk");
    write(&first, &dir).expect("the tree writes");
    let walked = walk(&dir);
    assert_eq!(walked.len(), first.len(), "every generated file lands");
    assert_eq!(tree_key(&walked), key, "the disk tree re-hashes to the key");

    // A second write is idempotent: the tree never drifts.
    write(&second, &dir).expect("the rewrite succeeds");
    assert_eq!(tree_key(&walk(&dir)), key, "a rewrite keeps the tree");
}

/// §5 W02 control: "planted non-determinism in gen ⇒ tree-hash mismatch
/// test." The planted generator iterates a `HashMap` when assembling each
/// crate, so its output order — and therefore its tree key — is not a
/// function of the spec. The honest generator's key stays stable; the
/// planted key breaks the match, proving the detector has teeth.
#[test]
fn the_planted_nondeterminism_breaks_the_tree_key() {
    let spec = CorpusSpec::new(12, 48, 3, 3).expect("the spec is valid");
    let honest = generate(&spec);
    let honest_again = generate(&spec);
    let honest_key = tree_key(&honest);
    assert_eq!(honest_key, tree_key(&honest_again), "honest gen is stable");

    let planted = planted_nondeterminism(&spec);
    let planted_key = tree_key(&planted);
    assert_ne!(
        honest_key, planted_key,
        "the tree-hash mismatch test catches the planted generator"
    );
}

/// §5 W02: "`bounds [--check]` writing `perf/bounds.json` with INV-12
/// tuples". §3.6 INV-12: "every recorded number carries commit, runner
/// class, corpus, command; targets labeled". Every recorded row and every
/// budget target carries the tuple, and the JSON is deterministic.
#[test]
fn the_bounds_report_carries_the_inv_12_tuple() {
    let context = RunnerContext {
        commit: "d6e46ab3103d687e933311dd61c1f9f883000ed2".to_owned(),
        runner_class: "DEV-SANDBOX",
        corpus: "CORPUS-2".to_owned(),
    };
    let rows = vec![BenchRow {
        bench: "bounds".to_owned(),
        command: "cargo bench -p smelt-cas --bench bounds".to_owned(),
        status: RowStatus::Pass,
        duration_us: 1_234,
    }];
    let budgets = xtask::bounds::budget_rows();
    assert_eq!(
        budgets.len(),
        smelt_cas::Metric::ALL.len(),
        "every §4.1 µs row is recorded as a target"
    );
    // The W31 launch half rides in the same report; a fixture probe keeps
    // this test's recording off the real seam.
    let launch = launch_section(Path::new("w02-report-fixture"), None, true);

    let json = report_json(&context, &rows, &budgets, &launch);
    let again = report_json(&context, &rows, &budgets, &launch);
    assert_eq!(json, again, "the recording is deterministic");
    for needle in [
        "\"commit\": \"d6e46ab3103d687e933311dd61c1f9f883000ed2\"",
        "\"runner_class\": \"DEV-SANDBOX\"",
        "\"corpus\": \"CORPUS-2\"",
        "\"command\": \"cargo bench -p smelt-cas --bench bounds\"",
        "\"budget_us\": 200",
        "\"basis\": \"derived\"",
    ] {
        assert!(
            json.contains(needle),
            "the INV-12 tuple is recorded: {needle}"
        );
    }

    let failed = vec![BenchRow {
        bench: "bounds".to_owned(),
        command: "cargo bench -p smelt-cas --bench bounds".to_owned(),
        status: RowStatus::Fail("a budget asserted in the bench tripped".to_owned()),
        duration_us: 1_234,
    }];
    let failed_json = report_json(&context, &failed, &budgets, &launch);
    assert!(
        failed_json.contains("\"status\": \"fail\""),
        "a failed row records its diagnostic"
    );
}

/// §4.3: "`--check` exits nonzero when any enforced budget exceeds target ×
/// 1.10" — the blaze rule. The cas benches assert their own §4.1 budgets,
/// so a failed bench row is an enforced budget breach; the decision core is
/// the cas `drive_bounds` oracle, whose verdicts pin the same semantics.
#[test]
fn check_exits_clean_only_when_every_bench_passes() {
    let pass = vec![BenchRow {
        bench: "bounds".to_owned(),
        command: "cargo bench -p smelt-cas --bench bounds".to_owned(),
        status: RowStatus::Pass,
        duration_us: 1,
    }];
    let fail = vec![BenchRow {
        bench: "image".to_owned(),
        command: "cargo bench -p smelt-cas --bench image".to_owned(),
        status: RowStatus::Fail("over budget".to_owned()),
        duration_us: 1,
    }];
    assert_eq!(check_rows(&pass), 0, "all green ⇒ exit 0");
    assert_eq!(check_rows(&fail), 1, "any failure ⇒ exit nonzero");

    // The oracle the rule delegates to: the honest fixture is clean, the
    // planted 25%-over warm edit trips both the blaze tolerance and the
    // §4.2 hard gate.
    let honest = smelt_cas::bounds_fixture();
    assert!(
        honest.violations.is_empty(),
        "the honest fixture has no violations"
    );
    let planted = smelt_cas::planted_over_budget();
    assert_eq!(planted.violations.len(), 2, "the plant trips both verdicts");
}

/// The real harness edge, through the binary: `bounds --check` runs the
/// named cas bench, records its INV-12 row into `perf/bounds.json`, and
/// exits 0 when the bench's own budget assertions hold.
#[test]
fn bounds_check_runs_a_cas_bench_and_records_it() {
    let dir = scratch("bounds");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the xtask crate")
        .to_path_buf();
    let perf = dir.join("perf");
    let (out, err, code) = run_xtask(
        &[
            "bounds",
            "--check",
            "--bench",
            "bounds",
            "--perf",
            perf.to_str().expect("the perf path is UTF-8"),
            "--root",
            root.to_str().expect("the root path is UTF-8"),
        ],
        &dir,
    );
    assert_eq!(
        code,
        Some(0),
        "the bounds bench passes its own budgets: {out}{err}"
    );
    let report = std::fs::read_to_string(perf.join("bounds.json")).expect("the report writes");
    assert!(
        report.contains("\"bounds\""),
        "the bench is recorded: {report}"
    );
    assert!(
        report.contains("\"status\": \"pass\""),
        "the verdict is recorded: {report}"
    );
    assert!(
        report.contains("\"command\": \"cargo bench -p smelt-cas --bench bounds\""),
        "the INV-12 command rides the row: {report}"
    );
    assert!(
        report.contains("\"commit\": \""),
        "the INV-12 commit rides the report: {report}"
    );
}

/// The bench enumeration the harness drives: the cas bench set is read
/// from the crate's `benches/` directory, sorted, deduplicated of its
/// `.rs` suffix — `bounds` among them.
#[test]
fn the_cas_bench_set_enumerates_sorted() {
    let bench_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../smelt-cas/benches");
    let names = cas_bench_names(&bench_dir).expect("the bench directory lists");
    assert!(names.contains(&"bounds".to_owned()));
    assert!(names.contains(&"image".to_owned()));
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "the enumeration is deterministic");
    assert!(
        names
            .iter()
            .all(|name| std::path::Path::new(name).extension().is_none()),
        "names carry no suffix"
    );
}
