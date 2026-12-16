//! W27 acceptance (`docs/ARCHITECTURE.md` §5, Phase P5) — fork-server test
//! execution + the `smelt test` CLI:
//!
//! > "Deliverables: one process per test via fork-server; parallel,
//! >  timeouts, retries; stored verdict records keyed (base key, `CodeId`s,
//! >  outside-reads); unchanged tests report stored verdicts.
//! >  Acceptance: `m5_test_cli.rs` — second run after a leaf edit reruns
//! >  only affected tests; verdict determinism (same inputs ⇒ same stored
//! >  verdict). Control: skip outside-reads in the key ⇒ stale-verdict
//! >  detector."
//!
//! The command's §1.4 lifecycle, driven end-to-end here on a CORPUS-2
//! variant: the real build lifecycle (worker pool, plugin attempt — the
//! lib sessions' selection records), one real `rustc --test` harness
//! session per crate (the `#[test]` markers' entered sets, §1.4 step 2's
//! postings), the §2.4.5 stock re-invocation that produces the real test
//! binaries, and the §1.4 step-3 fork-server — resident server processes
//! that fork one fresh child per attempt (`fork(2)`, `execv`, `waitpid`,
//! `kill`) — feeding the cas executor core ([`smelt_cas::drive_exec`]),
//! whose step-4 records land in the store under
//! [`Tag::TestResult`](smelt_cas::Tag::TestResult).
//!
//! The timeout test is the realness proof: a hanging test can only record
//! `Verdict::Timeout` if a live child process genuinely outlived its
//! deadline and was killed — no simulated executor produces that outcome.

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use smelt::test;
use smelt_cas::{CodeId, Key, TestSpec};

/// A CORPUS-2 variant: liba anchors one leaf and tests it directly; libb
/// depends on the leaf through `doubled`, tests it through that call edge,
/// and carries one isolated test that reaches nothing of the leaf. The
/// assertions are inequalities so the leaf edit (17 → 42) keeps every test
/// passing — the acceptance's verdict determinism compares like with like.
const LIBA: &str = "pub fn anchor() -> i32 {\n    17\n}\n\n#[test]\nfn anchor_test() {\n    assert!(anchor() >= 17);\n}\n";
const LIBB: &str = "pub fn doubled() -> i32 {\n    liba::anchor() * 2\n}\n\n#[test]\nfn doubled_test() {\n    assert!(doubled() >= 34);\n}\n\n#[test]\nfn isolated_test() {\n    assert!(7 >= 7);\n}\n";

/// A fixture workspace for the fork-server's isolation and timeout edges:
/// the `two_crate` shape plus a `stress` crate carrying one test that hangs
/// forever and one that passes. The hanging test can only ever reach a
/// verdict through the real kill path.
const STRESS_MANIFEST: &str =
    "[package]\nname = \"stress\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const STRESS: &str = "pub fn anchor() -> i32 {\n    17\n}\n\n#[test]\nfn hangs() {\n    loop {\n        std::thread::sleep(std::time::Duration::from_secs(1));\n    }\n}\n\n#[test]\nfn quick() {\n    assert!(anchor() >= 17);\n}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-w27-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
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

fn write_sources(dir: &Path, anchor_src: &str, dependent_src: Option<&str>) {
    fs::write(dir.join("liba/src/lib.rs"), anchor_src).expect("liba's source writes");
    if let Some(dependent) = dependent_src {
        fs::write(dir.join("libb/src/lib.rs"), dependent).expect("libb's source writes");
    }
}

/// One `crate::name verdict (n attempt[s])` line's parts, from the report.
fn line_for(report: &str, crate_name: &str, test_name: &str) -> String {
    let needle = format!("{crate_name}::{test_name} ");
    report
        .lines()
        .find(|line| line.trim_start().starts_with(&needle))
        .unwrap_or_else(|| panic!("the report carries a `{needle}` line:\n{report}"))
        .trim_start()
        .to_owned()
}

/// The §5 W27 acceptance: the first run executes every test in fresh
/// fork-server processes and stores the step-4 verdict records; the second
/// run after a leaf edit reruns exactly the two tests whose entered sets
/// reach the edit (the direct test and the dependent test through the
/// cross-crate call edge) and serves the isolated test its stored verdict;
/// a third run with no edits reruns nothing and reports the same verdicts —
/// the "same inputs ⇒ same stored verdict" clause.
#[test]
fn a_leaf_edit_reruns_only_the_tests_that_reach_it() {
    let dir = scratch("leaf");
    copy_fixture_into(&dir);
    write_sources(&dir, LIBA, Some(LIBB));

    // Run 1: the cold store has no stored verdicts and no baseline, so
    // every test runs through the fork-server and its record is stored.
    let first = test::run_at(&dir).expect("the first run succeeds");
    for (crate_name, test_name) in [
        ("liba", "anchor_test"),
        ("libb", "doubled_test"),
        ("libb", "isolated_test"),
    ] {
        let line = line_for(&first, crate_name, test_name);
        assert!(
            line.starts_with(&format!("{crate_name}::{test_name} ran: pass")),
            "run 1 executes every test fresh: {line}"
        );
    }
    assert!(
        first.contains("selection: 3 of 3 tests"),
        "run 1 selects the whole suite: {first}"
    );

    // The behaviour edit: 17 → 42 in liba's leaf body.
    let edited_anchor = LIBA.replace("    17\n", "    42\n");
    assert_ne!(edited_anchor, LIBA, "the edit is real");
    write_sources(&dir, &edited_anchor, None);

    // Run 2: exactly the reaching tests rerun; the isolated test — whose
    // entered set and outside reads are untouched by the edit — reports
    // the stored verdict its record carries.
    let second = test::run_at(&dir).expect("the second run succeeds");
    let anchor_line = line_for(&second, "liba", "anchor_test");
    let doubled_line = line_for(&second, "libb", "doubled_test");
    let isolated_line = line_for(&second, "libb", "isolated_test");
    assert!(
        anchor_line.starts_with("liba::anchor_test ran: pass"),
        "the direct test reruns: {anchor_line}"
    );
    assert!(
        doubled_line.starts_with("libb::doubled_test ran: pass"),
        "the dependent test reruns through the cross-crate call edge: {doubled_line}"
    );
    assert!(
        isolated_line == "libb::isolated_test stored: pass",
        "the isolated test serves its stored verdict: {isolated_line}"
    );
    assert!(
        second.contains("selection: 2 of 3 tests"),
        "run 2 reruns exactly the reaching tests: {second}"
    );

    // Run 3: no edit — nothing reruns, and every verdict is the stored
    // one: same inputs, same stored verdict (determinism).
    let third = test::run_at(&dir).expect("the third run succeeds");
    for (crate_name, test_name) in [
        ("liba", "anchor_test"),
        ("libb", "doubled_test"),
        ("libb", "isolated_test"),
    ] {
        let line = line_for(&third, crate_name, test_name);
        assert!(
            line == format!("{crate_name}::{test_name} stored: pass"),
            "run 3 reruns nothing and serves stored verdicts: {line}"
        );
    }
    assert!(
        third.contains("selection: 0 of 3 tests"),
        "run 3 selects nothing: {third}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The fork-server's real edges: one fresh process per attempt, the
/// timeout kill, and the retry budget. A test that hangs forever records
/// [`Verdict::Timeout`] only after `budget` genuine attempts — each in a
/// process that served exactly one attempt (the executor core's
/// [`smelt_cas::ExecViolation::ProcessReuse`] audit would fail the run
/// otherwise) — while the passing test in the same crate decides on its
/// first attempt.
#[test]
fn a_hanging_test_times_out_and_retries_in_fresh_processes() {
    let dir = scratch("timeout");
    copy_fixture_into(&dir);
    fs::create_dir_all(dir.join("stress/src")).expect("the stress crate lays out");
    fs::write(dir.join("stress/Cargo.toml"), STRESS_MANIFEST).expect("the stress manifest writes");
    fs::write(dir.join("stress/src/lib.rs"), STRESS).expect("the stress source writes");
    // The workspace members list and the lockfile carry the new member so
    // the content-based ingest sees it.
    let members = "[workspace]\nmembers = [\"liba\", \"libb\", \"stress\"]\nresolver = \"2\"\n";
    fs::write(dir.join("Cargo.toml"), members).expect("the members list rewrites");
    let lock = "version = 4\n\n[[package]]\nname = \"liba\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"libb\"\nversion = \"0.1.0\"\ndependencies = [\"liba\"]\n\n[[package]]\nname = \"stress\"\nversion = \"0.1.0\"\n";
    fs::write(dir.join("Cargo.lock"), lock).expect("the lock rewrites");

    let options = test::TestOptions {
        attempt_timeout: Duration::from_millis(300),
        attempt_budget: 2,
        ..test::TestOptions::default()
    };
    let report = test::run_at_with(&dir, &options).expect("the run succeeds");

    let hangs = line_for(&report, "stress", "hangs");
    assert!(
        hangs.starts_with("stress::hangs ran: timeout"),
        "the hanging test records the timeout verdict: {hangs}"
    );
    assert!(
        hangs.contains("(2 attempts)"),
        "the retry budget was spent: two fresh processes served one attempt each: {hangs}"
    );
    let quick = line_for(&report, "stress", "quick");
    assert!(
        quick.starts_with("stress::quick ran: pass"),
        "the passing test decides on its first attempt: {quick}"
    );

    // A second run: the stress crate's records exist now, nothing changed,
    // so the stored timeout verdict is served without touching the real
    // fork-server again.
    let second = test::run_at_with(&dir, &options).expect("the second run succeeds");
    let hangs_stored = line_for(&second, "stress", "hangs");
    assert!(
        hangs_stored == "stress::hangs stored: timeout",
        "the stored timeout verdict is served: {hangs_stored}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The §5 W27 control: a spec builder that skips outside-reads in the key
/// collapses two generations with different outside reads onto one result
/// key, and a verdict that flips under it is exactly the stale-verdict
/// exposure the plan names — the executor oracle must catch it as
/// [`smelt_cas::ExecViolation::VerdictDrift`]. The honest spec builder,
/// which folds the outside reads into the key, keeps the two generations
/// on distinct keys: no drift, both records stored.
#[test]
fn skipping_outside_reads_in_the_key_is_caught() {
    let test_key = Key::domain("smelt w27 control", &[b"some_test".as_slice()]);
    let entered = vec![CodeId::from_bytes([7; 32])];
    let outside_a = vec![Key::domain("smelt w27 control", &[b"fixture-a".as_slice()])];
    let outside_b = vec![Key::domain("smelt w27 control", &[b"fixture-b".as_slice()])];
    let generation_a = TestSpec {
        test: test_key,
        entered: entered.clone(),
        outside: outside_a,
    };
    let generation_b = TestSpec {
        test: test_key,
        entered: entered.clone(),
        outside: outside_b,
    };

    // The honest builder: generation A's verdict stores under its own key;
    // generation B — same test, same entered set, different outside reads,
    // flipped verdict — lands on a *different* key. No drift: both records
    // store, and the next generation reruns because its key is unanswered.
    let first = smelt_cas::drive_exec(
        std::slice::from_ref(&generation_a),
        &[smelt_cas::Attempt::of(
            test_key,
            11,
            smelt_cas::Outcome::Pass,
        )],
        1,
        &[],
    );
    assert!(first.violations.is_empty(), "{:?}", first.violations);
    let honest_record = first.records[0];
    let second = smelt_cas::drive_exec(
        std::slice::from_ref(&generation_b),
        &[smelt_cas::Attempt::of(
            test_key,
            12,
            smelt_cas::Outcome::Fail,
        )],
        1,
        &[honest_record],
    );
    assert!(
        second.violations.is_empty(),
        "distinct outside reads produce distinct keys: {:?}",
        second.violations
    );
    assert_ne!(
        second.records[0].key, honest_record.key,
        "generation B's key folds its own outside reads"
    );

    // The planted skip: both generations' keys drop the outside reads, so
    // they share one key — and the flipped verdict under that key is the
    // stale-verdict detector's catch.
    let skipped_a = test::planted_skip_outside_reads(&generation_a);
    let skipped_b = test::planted_skip_outside_reads(&generation_b);
    let planted_first = smelt_cas::drive_exec(
        &[skipped_a],
        &[smelt_cas::Attempt::of(
            test_key,
            21,
            smelt_cas::Outcome::Pass,
        )],
        1,
        &[],
    );
    let stale_record = planted_first.records[0];
    let planted = smelt_cas::drive_exec(
        &[skipped_b],
        &[smelt_cas::Attempt::of(
            test_key,
            22,
            smelt_cas::Outcome::Fail,
        )],
        1,
        &[stale_record],
    );
    assert!(
        planted
            .violations
            .contains(&smelt_cas::ExecViolation::VerdictDrift),
        "the planted skip is caught: {:?}",
        planted.violations
    );
}
