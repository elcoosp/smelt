//! W84 acceptance: `xtask perf` is the one command for the measured perf
//! ratchet.
//!
//! `--dry-run` prints the exact measure and ratchet commands and exits 0
//! without running them; a full run against the shipped baselines exits 0
//! and writes the report; an unknown `--only` row fails loudly with the
//! measurement tool's own message; and a missing `python3` is reported
//! honestly with a non-zero exit.

use std::fs;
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

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "smelt-w84-xtask-perf-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the scratch dir");
    dir
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn smelt_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("SMELT_BIN") {
        return PathBuf::from(bin);
    }
    let fallback = repo_root().join("target/debug/smelt");
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(dir).join("debug/smelt"));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            if ancestor.file_name().is_some_and(|name| name == "debug") {
                candidates.push(ancestor.join("smelt"));
                break;
            }
        }
    }
    candidates.push(fallback.clone());
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or(fallback)
}

#[test]
fn dry_run_prints_both_commands_and_exits_zero() {
    let dir = scratch("dry-run");
    let report = dir.join("report.json");
    let output = Command::new(xtask_bin())
        .arg("perf")
        .arg("--only")
        .arg("du-walk")
        .arg("--report")
        .arg(&report)
        .arg("--strict")
        .arg("--dry-run")
        .output()
        .expect("xtask runs");
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "--dry-run exits 0: {text}\n{}",
        stderr(&output)
    );
    assert!(text.contains("scripts/perf-measure.py"), "{text}");
    assert!(text.contains("--only du-walk"), "{text}");
    assert!(text.contains("--out"), "{text}");
    assert!(text.contains(&report.display().to_string()), "{text}");
    assert!(text.contains("scripts/perf-ratchet.py"), "{text}");
    assert!(text.contains("--baselines"), "{text}");
    assert!(text.contains("perf/baselines.json"), "{text}");
    assert!(text.contains("--report"), "{text}");
    assert!(text.contains("--strict"), "{text}");
    assert!(!report.exists(), "--dry-run must not run the measurement");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_full_run_writes_the_report_and_passes_the_shipped_baselines() {
    let bin = smelt_bin();
    assert!(
        bin.is_file(),
        "the smelt binary is missing at {} (build it or set SMELT_BIN)",
        bin.display()
    );
    let dir = scratch("full");
    let report = dir.join("report.json");
    let output = Command::new(xtask_bin())
        .arg("perf")
        .arg("--report")
        .arg(&report)
        .env("SMELT_BIN", &bin)
        .output()
        .expect("xtask runs");
    let text = stdout(&output);
    assert!(
        report.is_file(),
        "the report is written at {}: {text}\n{}",
        report.display(),
        stderr(&output)
    );
    let docs = fs::read_to_string(&report).expect("read the report");
    assert!(docs.contains("smelt.perf.report.v1"), "{docs}");
    // The ratchet's numbers are pinned to one host (perf/baselines.json), so
    // the verdict only binds where the measured host label matches it: a
    // different host (a CI runner) still proves the measurement ran and the
    // report landed, never the pass itself.
    let baselines =
        fs::read_to_string(repo_root().join("perf/baselines.json")).expect("read the baselines");
    let pinned = baselines
        .split("\"host\"")
        .nth(1)
        .and_then(|rest| rest.split('"').nth(1))
        .expect("the baselines name their host");
    if docs.contains(&format!("\"{pinned}\"")) {
        assert!(
            output.status.success(),
            "the full perf run exits 0 on the pinned host: {text}\n{}",
            stderr(&output)
        );
        assert!(text.contains("PASS"), "{text}");
        assert!(text.contains("verdict: clean"), "{text}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_only_row_fails_loudly() {
    let dir = scratch("unknown-row");
    let report = dir.join("report.json");
    let output = Command::new(xtask_bin())
        .arg("perf")
        .arg("--only")
        .arg("no-such-row")
        .arg("--report")
        .arg(&report)
        .output()
        .expect("xtask runs");
    assert!(
        !output.status.success(),
        "an unknown --only row is a failure"
    );
    let errors = stderr(&output);
    assert!(errors.contains("--only"), "{errors}");
    assert!(errors.contains("invalid choice"), "{errors}");
    assert!(errors.contains("no-such-row"), "{errors}");
    assert!(!report.exists(), "nothing measured, no report written");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_python3_is_reported_honestly() {
    let dir = scratch("no-python");
    let report = dir.join("report.json");
    let output = Command::new(xtask_bin())
        .arg("perf")
        .arg("--report")
        .arg(&report)
        .env("PATH", "/nonexistent-smelt-w84-bin")
        .output()
        .expect("xtask runs");
    assert_eq!(
        output.status.code(),
        Some(1),
        "a missing interpreter is a run failure, not a panic: {}",
        stderr(&output)
    );
    let errors = stderr(&output);
    assert!(errors.contains("python3"), "{errors}");
    assert!(errors.contains("not found"), "{errors}");
    let _ = fs::remove_dir_all(&dir);
}
