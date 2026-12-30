//! W111 acceptance: the warm `smelt test` no-op serves the stored
//! verdicts, keeps the unchanged harness binaries, and renders the same
//! `--json` answer on both no-op runs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use smelt::test;

const LIBA: &str = "pub fn anchor() -> i32 {\n    17\n}\n\n#[test]\nfn anchor_test() {\n    assert!(anchor() >= 17);\n}\n";
const LIBB: &str = "pub fn doubled() -> i32 {\n    liba::anchor() * 2\n}\n\n#[test]\nfn doubled_test() {\n    assert!(doubled() >= 34);\n}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w111-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn harness_binaries(project: &Path) -> BTreeMap<PathBuf, SystemTime> {
    let root = project.join("target/smelt/out-smelt-test");
    let mut binaries = BTreeMap::new();
    for entry in fs::read_dir(&root).expect("the harness dir exists") {
        let entry = entry.unwrap();
        if !entry.file_type().unwrap().is_dir() {
            continue;
        }
        let dir = entry.path();
        for name in ["liba", "libb"] {
            let binary = dir.join(name);
            if binary.is_file() {
                let stamp = fs::metadata(&binary).unwrap().modified().unwrap();
                binaries.insert(binary, stamp);
            }
        }
    }
    binaries
}

#[test]
fn warm_test_no_op_serves_stored_verdicts_and_keeps_harness_binaries() {
    let project = scratch("noop");
    copy_fixture_into(&project);
    fs::write(project.join("liba/src/lib.rs"), LIBA).unwrap();
    fs::write(project.join("libb/src/lib.rs"), LIBB).unwrap();

    let first = test::run_at(&project).expect("the cold test run succeeds");
    assert!(
        first.contains("selection: 2 of 2 tests"),
        "the cold run selects every test: {first}"
    );
    assert!(
        first.contains("liba::anchor_test ran: pass")
            && first.contains("libb::doubled_test ran: pass"),
        "the cold run executes the tests through the fork-server: {first}"
    );
    let binaries = harness_binaries(&project);
    assert_eq!(binaries.len(), 2, "one harness binary per crate");

    let second = test::run_at(&project).expect("the warm test run succeeds");
    assert!(
        second.contains("selection: 0 of 2 tests (2 stored)"),
        "the warm no-op reruns nothing: {second}"
    );
    assert!(
        second.contains("liba::anchor_test stored: pass")
            && second.contains("libb::doubled_test stored: pass"),
        "the warm no-op serves the stored verdicts: {second}"
    );
    assert_eq!(
        harness_binaries(&project),
        binaries,
        "the unchanged harness binaries are kept across the no-op run"
    );

    let first_json = test::run_at_with_json(&project, &test::TestOptions::default())
        .expect("the first json no-op succeeds");
    let second_json = test::run_at_with_json(&project, &test::TestOptions::default())
        .expect("the second json no-op succeeds");
    assert_eq!(
        first_json, second_json,
        "the no-op --json answer is stable across runs"
    );
    assert!(
        first_json.contains("\"status\":\"stored\"") && first_json.contains("\"verdict\":\"pass\""),
        "the json rows carry the stored verdicts: {first_json}"
    );
    let _ = fs::remove_dir_all(&project);
}
