//! W26 acceptance (`docs/ARCHITECTURE.md` §5, Phase P5) — behaviour
//! identity from live tcx + postings + selection:
//!
//! > "Deliverables: behaviour identity from live types/dispatch reach;
//! >  code→tests reverse index; selection = entered-code intersection.
//! >  Acceptance: `m5_selection.rs` — edit a leaf ⇒ exactly the reaching
//! >  tests selected (planted over/under-invalidation controls,
//! >  INV-02/04)."
//!
//! The plugin's `codegen_crate` derives every body's behaviour identity
//! (`CodeId`, §2.4.2) from the live `rustc_middle` MIR — normalized body +
//! overflow bit + dispatch reach — and records the per-crate selection
//! record. The reverse index is the cas [`Postings`] core fed from the
//! `#[test]` items' entered sets (read from the harness expansion's
//! inert `rustc_test_marker` — the marker only exists in a harness
//! session, so the acceptance drives one real `rustc --test` session per
//! crate with the plugin loaded through `-Zcodegen-backend`, the same
//! argv shape and flags the coordinator's workers compile with, and the
//! same `SMELT_CAS`/`SMELT_FALLBACKS` handle env); the changed set is the
//! compile-key diff between two coordinator builds bound to the code
//! identities it invalidated, the cross-crate callee resolved through the
//! dependency's own record (§1.4: identities are computed *from CAS*).
//! The gate: a liba leaf edit selects exactly the tests whose entered set
//! reaches the edited body — the direct test in liba and the dependent
//! test in libb through the cross-crate call edge — and never the
//! isolated test (over-invalidation control); a comment edit changes no
//! binding at all (under-invalidation control: hashing raw source would).
//!
//! The harness sessions exit nonzero by design: the plugin's empty Forge
//! subset declines the crate and aborts with the §2.4.5 fallback
//! diagnostic — the stock re-invocation is the coordinator's business
//! (W06), not this session's. What the acceptance reads is the selection
//! record the plugin wrote *before* that abort.
//!
//! [`Postings`]: smelt_cas::Postings

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{CodeId, FileStore, Postings, SelectionRecord, Store, select};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// Build the driver binary and the plugin dylib (cargo is a no-op when
/// fresh): the tests drive the real coordinator edge through real worker
/// processes (INV-07), and only the loaded plugin's `codegen_crate`
/// writes selection records.
fn build_targets() {
    let root = target_dir()
        .parent()
        .expect("target has a parent")
        .to_path_buf();
    for args in [
        ["build", "-p", "smelt-driver", "--bin", "smelt-driver"].as_slice(),
        ["build", "-p", "smelt-codegen"].as_slice(),
    ] {
        let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(args)
            .current_dir(&root)
            .status()
            .expect("cargo runs");
        assert!(built.success(), "{args:?} builds");
    }
}

/// The plugin dylib this package built: `crate-type = ["lib", "dylib"]`
/// produces the dylib beside the rlib.
fn plugin_dylib() -> PathBuf {
    target_dir().join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w26-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the copy root creates");
    for entry in fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}

/// A CORPUS-2 variant with a test suite: liba anchors one leaf and tests
/// it directly; libb depends on the leaf through `doubled`, tests it
/// through that call edge, and carries one isolated test that reaches
/// nothing of the leaf. The selection must tell the three apart.
const LIBA: &str = "pub fn anchor() -> i32 {\n    17\n}\n\n#[test]\nfn anchor_test() {\n    assert_eq!(anchor(), 17);\n}\n";
const LIBB: &str = "pub fn doubled() -> i32 {\n    liba::anchor() * 2\n}\n\n#[test]\nfn doubled_test() {\n    assert_eq!(doubled(), 34);\n}\n\n#[test]\nfn isolated_test() {\n    assert_eq!(7, 7);\n}\n";

fn write_sources(dir: &Path, anchor_src: &str, dependent_src: &str) {
    fs::write(dir.join("liba/src/lib.rs"), anchor_src).expect("liba's source writes");
    fs::write(dir.join("libb/src/lib.rs"), dependent_src).expect("libb's source writes");
}

/// The coordinator's out dir for the dev profile — the same derivation
/// `run_build` applies, so the harness sessions bind the rlibs the
/// coordinator's workers produced.
fn out_dir(dir: &Path) -> PathBuf {
    dir.join("target/smelt/out")
}

/// Build a CORPUS-2 variant with the plugin attempted and return each
/// crate's selection record as the coordinator's lib sessions wrote it:
/// the per-body compile-key→`CodeId` bindings (read before any harness
/// session replaces the address).
fn lib_selections(dir: &Path) -> BTreeMap<String, SelectionRecord> {
    build_targets();
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(target_dir().join("smelt-driver")),
        plugin: None, // beside the driver binary: the plugin attempt runs
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds");
    read_selections(dir)
}

/// Read the two crates' selection records from the evidence store, under
/// the session kind's key: the lib sessions' records ride
/// [`smelt_cas::selection_key`] and the harness sessions' ride
/// [`smelt_cas::harness_selection_key`] (the M1 warm-verdict fix — the
/// harness record's bindings fold the `cfg(test)` items and must never
/// ride the lib record's key the next run diffs against).
fn read_selections_with(
    dir: &Path,
    key_of: fn(&str) -> smelt_cas::Key,
) -> BTreeMap<String, SelectionRecord> {
    let fallbacks =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let mut records = BTreeMap::new();
    for name in ["liba", "libb"] {
        let (_, bytes) = fallbacks
            .get(&key_of(name))
            .expect("the store probes")
            .unwrap_or_else(|| panic!("`{name}` carries a selection record (the plugin ran)"));
        let record = SelectionRecord::decode(&bytes).expect("the selection record decodes");
        records.insert(name.to_owned(), record);
    }
    records
}

/// The lib sessions' records (the changed set's current side).
fn read_selections(dir: &Path) -> BTreeMap<String, SelectionRecord> {
    read_selections_with(dir, smelt_cas::selection_key)
}

/// The harness sessions' records (the postings' source).
fn read_harness_selections(dir: &Path) -> BTreeMap<String, SelectionRecord> {
    read_selections_with(dir, smelt_cas::harness_selection_key)
}

/// Drive one real `rustc --test` session per crate with the plugin
/// loaded (§2.4.1: the `-Zcodegen-backend` dylib is the real seam), the
/// argv shape and flags the coordinator's workers compile with, and the
/// coordinator's handle env — the harness expansion runs, so the
/// `#[test]` items carry the inert `rustc_test_marker` the plugin's
/// discovery reads, and the plugin writes the harness session's record
/// (the markers, the entered sets, and the cross-crate callees resolved
/// through the dependency's own record) before the §2.4.5 fallback aborts
/// the session. The sessions' nonzero exits are expected: the abort *is*
/// the recorded fallback.
fn harness_selections(dir: &Path) -> BTreeMap<String, SelectionRecord> {
    build_targets();
    let plugin = plugin_dylib();
    let arena = dir.join("target/smelt/arena.cas");
    let fallbacks = dir.join("target/smelt/fallbacks.cas");
    let out = out_dir(dir);
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    for (name, source, externs) in [
        ("liba", dir.join("liba/src/lib.rs"), Vec::new()),
        (
            "libb",
            dir.join("libb/src/lib.rs"),
            vec![format!("liba={}", out.join("libliba.rlib").display())],
        ),
    ] {
        let mut args = vec![
            "--edition=2021".to_owned(),
            "--test".to_owned(),
            "--crate-name".to_owned(),
            name.to_owned(),
            "-Cdebuginfo=0".to_owned(),
            "-Copt-level=0".to_owned(),
            format!("--out-dir={}", out.display()),
            format!("-Ldependency={}", out.display()),
            format!("-Zcodegen-backend={}", plugin.display()),
            source.display().to_string(),
        ];
        for binding in &externs {
            args.push("--extern".to_owned());
            args.push(binding.clone());
        }
        let status = Command::new(&rustc)
            .args(&args)
            .env("SMELT_CAS", &arena)
            .env("SMELT_FALLBACKS", &fallbacks)
            .status()
            .expect("rustc runs");
        assert!(
            !status.success(),
            "the harness session's plugin abort is expected for {name}"
        );
    }
    eprintln!("HARNESS SESSIONS DONE");
    read_harness_selections(dir)
}

/// The coordinator's selection inputs for the next `smelt test`: the
/// reverse index (code→tests) folded from the harness records' entered
/// sets, and the changed set bound from the lib records' compile-key
/// diffs between the two builds.
fn postings_and_changed(
    harness: &BTreeMap<String, SelectionRecord>,
    baseline: &BTreeMap<String, SelectionRecord>,
    after: &BTreeMap<String, SelectionRecord>,
) -> (Postings, Vec<CodeId>) {
    let mut postings = Postings::new();
    for record in harness.values() {
        for test in record.test_keys() {
            let entered = record.entered_of(&test).expect("the entered set exists");
            postings.record(test, &entered);
        }
    }
    let mut changed = Vec::new();
    for (name, record) in after {
        let previous = baseline
            .get(name)
            .expect("both builds record the same crates");
        changed.extend(record.changed(previous));
    }
    changed.sort_unstable();
    changed.dedup();
    (postings, changed)
}

/// The test key the plugin records for `item` in `crate_name` — the
/// report identity the postings answer with (§1.4 "code→tests reverse
/// index"; the spelling is the report's, never the code identity's).
fn expected_test_key(crate_name: &str, item: &str) -> smelt_cas::Key {
    smelt_cas::test_key(crate_name, item)
}

/// The §5 W26 acceptance: a leaf edit selects exactly the reaching tests.
/// liba's `anchor` body changes; the direct test (`liba::anchor_test`) and
/// the dependent test (`libb::doubled_test`, through the cross-crate call
/// edge resolved from liba's own record) must be selected;
/// `libb::isolated_test` must not (planted over-invalidation control).
#[test]
fn a_leaf_edit_selects_exactly_the_tests_that_reach_it() {
    let dir = scratch("leaf");
    copy_fixture_into(&dir);
    write_sources(&dir, LIBA, LIBB);
    let baseline = lib_selections(&dir);
    let baseline_postings = harness_selections(&dir);
    assert!(
        !baseline_postings["liba"].entered().is_empty(),
        "the harness session's markers carry the test inventory"
    );
    assert!(
        !baseline_postings["libb"].entered().is_empty(),
        "libb's harness session carries its test inventory"
    );

    // The behaviour edit: 17 → 42 in liba's leaf body.
    let edited_anchor = &LIBA.replace("    17\n", "    42\n");
    assert_ne!(edited_anchor, LIBA, "the edit is real");
    write_sources(&dir, edited_anchor, LIBB);
    let baseline_lib = baseline;
    let after = lib_selections(&dir);
    let postings_record = harness_selections(&dir);

    // liba's bindings differ by exactly the edited body's compile key;
    // libb's bindings are untouched (the callee interface did not change).
    let (added, removed) = baseline_lib["liba"].diff_bindings(&after["liba"]);
    assert_eq!(
        (added.len(), removed.len()),
        (1, 1),
        "exactly one body's binding changed: +{added:?} -{removed:?}"
    );
    assert_eq!(
        baseline_lib["libb"].bindings(),
        after["libb"].bindings(),
        "libb's bindings are untouched by liba's body edit"
    );

    // The changed set names the edited body's code identity; the postings
    // intersect it with the entered sets and answer exactly the two
    // reaching tests.
    let (postings, changed) = postings_and_changed(&postings_record, &baseline_lib, &after);
    assert!(
        !changed.is_empty(),
        "the edited leaf's code identity is in the changed set"
    );
    let mut selected = select(&postings, &changed);
    selected.sort_unstable();
    // The marker's symbol skips the root module segment (the harness's
    // own `TestDesc` name spelling): "anchor_test", not "liba::anchor_test".
    let mut expected = vec![
        expected_test_key("liba", "anchor_test"),
        expected_test_key("libb", "doubled_test"),
    ];
    expected.sort_unstable();
    assert_eq!(
        selected, expected,
        "exactly the reaching tests are selected (INV-02: no under-selection, \
         no over-selection)"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The planted under-invalidation control (INV-04): a comment edit
/// compiles nothing, so every binding, every entered set, and the changed
/// set are identical — zero tests are selected. A derivation that hashed
/// raw source instead of normalized MIR would select here.
#[test]
fn a_comment_edit_selects_no_tests() {
    let dir = scratch("comment");
    copy_fixture_into(&dir);
    write_sources(&dir, LIBA, LIBB);
    let baseline = lib_selections(&dir);

    let commented = format!("// annotated for the edit-invariance gate\n{LIBA}");
    write_sources(&dir, &commented, LIBB);
    let after = lib_selections(&dir);

    assert_eq!(
        baseline["liba"].bindings(),
        after["liba"].bindings(),
        "a comment edit compiles nothing: liba's bindings are identical"
    );
    assert_eq!(
        baseline["libb"], after["libb"],
        "a comment edit compiles nothing: libb's record is identical"
    );

    let (postings, changed) = postings_and_changed(&baseline, &baseline, &after);
    assert!(
        changed.is_empty(),
        "the changed set is empty when nothing compiled"
    );
    assert!(
        select(&postings, &changed).is_empty(),
        "no test is selected when nothing compiled"
    );

    fs::remove_dir_all(&dir).unwrap();
}
