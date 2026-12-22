//! W53 slice-2 acceptance (`docs/ARCHITECTURE.md` §5, Phase P11): the
//! smelt test path rides the panic call end to end.
//!
//! > "…the covered overflow edge invokes the stock panic symbol
//! >  (`core::panicking`) via the emitter's GOT-indirect call seam with the
//! >  correct message class + Location, so a `#[should_panic]` test and
//! >  `catch_unwind` behave identically to stock **through the REAL plugin
//! >  + the smelt test path**; a differential `should_panic` leg (overflow
//! >  arm panics with the stock message, non-overflow arm value-correct)
//! >  replaces the SIGILL trap control; the no-silent-wrapping invariant
//! >  and INV-04/byte-identity hold."
//!
//! The leg rides the REAL edges (INV-07): the real `smelt test` command
//! drives the covered build lifecycle (the plugin's attempts emit the
//! covered bodies with their W53 panic edges — the default dev flags the
//! harness-side semantics share), the harness stock re-invocation compiles
//! the crate's own `#[should_panic]` tests, the fork-server executes them,
//! and the covered image ride (W20's "build test image (same peregrine
//! path as run)") links the emitted ingots with the stock panic body bound
//! and probes every covered body through the GOT with the W53
//! differential's own overflow pair. `add`'s edge fires under the probe —
//! the report carries the STOCK message class the forged edge raised,
//! caught in-process, never a crash — while its non-overflow neighbours
//! (`sub`, `mul`, the fixtures' anchors) answer with their values, which
//! is the no-silent-wrapping lever's test-path control: the plumbing does
//! not invent panics, the edge fires them. The stock comparator compiles
//! the same suite with a plain `rustc --test` session: the verdicts match,
//! which is "behaves identically to stock".

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::{Path, PathBuf};
use std::process::Command;

/// The panic-edge fixture: the covered arithmetic bodies (the W53 panic
/// edges) and the harness-side suite — the value-correct test and the
/// three `#[should_panic]` tests the stock message classes satisfy.
const EDGE_LIB: &str = "\
pub fn add(a: i64, b: i64) -> i64 {
    a + b
}

pub fn sub(a: i64, b: i64) -> i64 {
    a - b
}

pub fn mul(a: i64, b: i64) -> i64 {
    a * b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_values() {
        assert_eq!(add(2, 3), 5);
        assert_eq!(sub(7, 4), 3);
        assert_eq!(mul(3, 4), 12);
    }

    #[test]
    #[should_panic(expected = \"attempt to add with overflow\")]
    fn add_overflows() {
        let _ = add(i64::MAX, 1);
    }

    #[test]
    #[should_panic(expected = \"attempt to subtract with overflow\")]
    fn sub_overflows() {
        let _ = sub(i64::MIN, 1);
    }

    #[test]
    #[should_panic(expected = \"attempt to multiply with overflow\")]
    fn mul_overflows() {
        let _ = mul(1 << 31, 1 << 33);
    }
}
";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-test-w53-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the copy root creates");
    for entry in std::fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}

/// The two-crate workspace copy with the panic-edge crate planted beside
/// liba/libb: the `smelt test` command drives the whole workspace.
fn workspace_with(name: &str) -> PathBuf {
    let dir = scratch(name);
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, &dir);
    std::fs::create_dir_all(dir.join("edge").join("src")).expect("the fixture crate creates");
    std::fs::write(
        dir.join("edge").join("Cargo.toml"),
        "[package]\nname = \"edge\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("the manifest writes");
    std::fs::write(dir.join("edge").join("src").join("lib.rs"), EDGE_LIB)
        .expect("the lib source writes");
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            "members = [\"liba\", \"libb\"]",
            "members = [\"liba\", \"libb\", \"edge\"]",
        ),
    )
    .expect("the workspace members update");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"edge\"\nversion = \"0.1.0\"\n"),
    )
    .expect("the lock updates");
    dir
}

/// The real CLI edge: `smelt test` in `dir`, stdout captured; the child's
/// stderr (the §2.4.5 diagnostics) rides the test's own log, and any
/// failure's message carries both streams.
fn smelt_test(dir: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("test")
        .current_dir(dir)
        .output()
        .expect("the smelt binary spawns");
    eprintln!(
        "--- smelt test stderr ---\n{}--- end stderr ---",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "`smelt test` must succeed: {}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).expect("the report is UTF-8")
}

/// The stock comparator: one plain `rustc --test` session over the same
/// suite (no plugin, no driver) — the verdicts the smelt test path must
/// match exactly ("behaves identically to stock").
fn stock_suite(dir: &Path) -> String {
    let out = dir.join("target/stock-comparator");
    std::fs::create_dir_all(&out).expect("the comparator out dir creates");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let binary = out.join("edge");
    let compiled = Command::new(&rustc)
        .args([
            "--edition=2021",
            "--test",
            "--crate-name",
            "edge",
            "-Cdebuginfo=0",
            "-Copt-level=0",
            "-o",
        ])
        .arg(&binary)
        .arg(dir.join("edge").join("src").join("lib.rs"))
        .current_dir(dir)
        .output()
        .expect("the stock session spawns");
    assert!(
        compiled.status.success(),
        "the stock comparator compiles: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let run = Command::new(&binary)
        .output()
        .expect("the stock harness runs");
    assert!(
        run.status.success(),
        "the stock suite passes: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).expect("the stock report is UTF-8")
}

/// The acceptance: the suite's verdicts under `smelt test` match the stock
/// executor's on the same sources, and the covered image ride binds the
/// covered bodies with the stock panic extern bound — `add`'s edge fires
/// under the probe with the STOCK message class (caught in-process), its
/// non-overflow neighbours answer with their values through the GOT.
#[test]
fn the_test_path_rides_the_panic_call_end_to_end() {
    let dir = workspace_with("ride");

    let report = smelt_test(&dir);

    // The harness-side verdicts: the should_panic trio and the value test
    // all pass, under the fork server, exactly as the stock executor
    // answers (the comparator below).
    for (test, verdict) in [
        ("tests::clean_values", "pass"),
        ("tests::add_overflows", "pass"),
        ("tests::sub_overflows", "pass"),
        ("tests::mul_overflows", "pass"),
    ] {
        let line = format!("edge::{test} ran: {verdict}");
        assert!(
            report.contains(&line),
            "the harness-side suite answers through the fork server: {report}"
        );
    }

    // The stock comparator: the same four tests pass under a plain
    // `rustc --test` session — the verdicts are identical to stock.
    let stock = stock_suite(&dir);
    assert!(
        stock.contains("4 passed"),
        "the stock comparator runs the same suite: {stock}"
    );

    // The covered image ride: five covered bodies bound (the plugin's
    // emits, the W53 panic edges included), the stock panic extern bound.
    assert!(
        report.contains(
            "covered image ride: 5 covered bodies bound, the stock panic extern bound (W53)"
        ),
        "the covered image ride binds the covered bodies: {report}"
    );

    // The end-to-end panic call: `add`'s forged edge fires under the
    // differential's own pair, and the stock message class lands in the
    // report — caught through the bound panic body and the registered D-08
    // chain, never a crash.
    let panic_line = report
        .lines()
        .find(|line| line.contains("panic: attempt to add with overflow"))
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            panic!("the forged overflow edge panicked with the stock class: {report}")
        });

    // The no-silent-wrapping control: the non-overflow neighbours answer
    // with VALUES through the same bound ride — the plumbing does not
    // invent panics, only the edge fires them. A wrapping-instead-of-
    // checked encode would turn `add`'s answer into the wrapped word
    // (i64::MIN) and this leg's panic line would vanish.
    assert!(
        report.contains("-> 9223372036854775806"),
        "`sub` answers its value through the same ride: {report}"
    );
    assert!(
        report
            .lines()
            .any(|line| line.contains("-> 9223372036854775807")),
        "`mul` answers its value through the same ride: {report}"
    );
    assert!(
        report.contains("-> 17") && report.contains("-> 34"),
        "liba's anchor and libb's doubled answer through the GOT: {report}"
    );

    let _ = panic_line;
    let _ = std::fs::remove_dir_all(&dir);
}
