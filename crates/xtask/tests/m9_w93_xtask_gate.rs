//! W93 acceptance: `xtask gate` runs the CI gates locally and prints a
//! summary.
//!
//! `--list` prints every gate and its exact command and exits 0; skipping
//! every leg but fmt runs only the fmt gate and exits 0 on a formatted
//! tree; an unknown gate name fails loudly with a usage message. The full
//! test leg is never run from these tests.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels below the root")
        .to_path_buf()
}

fn xtask_bin() -> &'static str {
    env!("CARGO_BIN_EXE_xtask")
}

fn xtask(args: &[&str]) -> Output {
    Command::new(xtask_bin())
        .args(args)
        .current_dir(repo_root())
        .output()
        .expect("xtask runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn list_prints_every_gate_and_its_command_and_exits_zero() {
    let output = xtask(&["gate", "--list"]);
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "--list exits 0: {text}\n{}",
        stderr(&output)
    );
    assert!(text.contains("fmt:"), "{text}");
    assert!(text.contains("clippy:"), "{text}");
    assert!(text.contains("scan:"), "{text}");
    assert!(text.contains("tests:"), "{text}");
    assert!(text.contains("cargo fmt --all -- --check"), "{text}");
    assert!(
        text.contains(
            "cargo clippy --workspace --all-targets --all-features -- -D warnings -W clippy::pedantic"
        ),
        "{text}"
    );
    assert!(text.contains("grep -rnE"), "{text}");
    assert!(
        text.contains("src/ crates/ tests/ benches/ examples/ build.rs"),
        "{text}"
    );
    assert!(
        text.contains("RUST_TEST_THREADS=1 cargo test --workspace --all-features"),
        "{text}"
    );
}

#[test]
fn skipping_every_other_gate_runs_only_fmt() {
    let output = xtask(&[
        "gate", "--skip", "clippy", "--skip", "scan", "--skip", "tests",
    ]);
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "fmt alone is green on this tree: {text}\n{}",
        stderr(&output)
    );
    assert!(text.contains("=== gate fmt ==="), "{text}");
    assert!(text.contains("cargo fmt --all -- --check"), "{text}");
    assert!(text.contains("gate fmt: ok"), "{text}");
    assert!(!text.contains("=== gate clippy ==="), "{text}");
    assert!(!text.contains("=== gate scan ==="), "{text}");
    assert!(!text.contains("=== gate tests ==="), "{text}");
}

#[test]
fn an_unknown_gate_name_fails_with_a_usage_message() {
    let output = xtask(&["gate", "no-such-gate"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "an unknown gate is a usage error: {}",
        stderr(&output)
    );
    let errors = stderr(&output);
    assert!(errors.contains("unknown gate"), "{errors}");
    assert!(errors.contains("no-such-gate"), "{errors}");
    assert!(errors.contains("commands:"), "{errors}");

    let skip = xtask(&["gate", "--skip", "no-such-gate"]);
    assert_eq!(
        skip.status.code(),
        Some(2),
        "an unknown --skip name is a usage error: {}",
        stderr(&skip)
    );
    let errors = stderr(&skip);
    assert!(errors.contains("unknown gate"), "{errors}");
    assert!(errors.contains("no-such-gate"), "{errors}");
    assert!(errors.contains("commands:"), "{errors}");
}

#[test]
fn help_lists_the_gate_command() {
    let output = xtask(&["--help"]);
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "help exits 0: {text}\n{}",
        stderr(&output)
    );
    assert!(text.contains("gate [--skip"), "{text}");
    assert!(text.contains("--keep-going"), "{text}");
    assert!(text.contains("--list"), "{text}");
}
