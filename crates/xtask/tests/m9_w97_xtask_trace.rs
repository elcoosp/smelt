//! W97 acceptance: `xtask trace <FILE> [--json]` reads a `smelt.trace.v1`
//! file back and summarises its units, phase rows and runs.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const TRACE: &str = r#"{
  "schema": "smelt.trace.v1",
  "generation": 7,
  "already_built": false,
  "fe_cap": 4,
  "units": [
    {"package": "liba", "name": "liba", "kind": "lib", "profile": "dev", "rlib": "/tmp/liba.rlib", "output_key": "aa", "rebuilt": true},
    {"package": "libb", "name": "libb", "kind": "lib", "profile": "dev", "rlib": "/tmp/libb.rlib", "output_key": "bb", "rebuilt": false}
  ],
  "phases": [
    {"phase": "store_open", "us": 40, "bytes": 512, "count": 1},
    {"phase": "content_hash", "us": 900, "bytes": 4096, "count": 12}
  ],
  "runs": [
    {"unit": 0, "graph_index": 0, "package": "liba", "name": "liba", "phase": "fe", "class": "P", "start_us": 0, "commit_us": 10, "dispatched": true, "joint": false, "speculated": false, "session_wall_us": 8}
  ],
  "fe_deps": [[0]],
  "poll_commits": [
    {"unit": 0, "package": "liba", "name": "liba", "latency_us": 120, "boundary": "poll"}
  ]
}"#;

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("smelt-m9-w97-trace-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn xtask_bin() -> &'static str {
    env!("CARGO_BIN_EXE_xtask")
}

#[test]
fn a_trace_summarises_its_units_phases_and_runs() {
    let dir = scratch("text");
    let path = dir.join("trace.json");
    fs::write(&path, TRACE).expect("fixture writes");
    let out = Command::new(xtask_bin())
        .args(["trace", &path.display().to_string()])
        .output()
        .expect("xtask runs");
    assert!(out.status.success(), "trace exits 0");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("generation 7 (built)"), "{text}");
    assert!(text.contains("units 2 (1 rebuilt, 1 reused)"), "{text}");
    assert!(
        text.contains("content_hash"),
        "the phase rows print: {text}"
    );
    assert!(
        text.find("content_hash") < text.find("store_open"),
        "phase rows sort by microseconds, heaviest first: {text}"
    );
    assert!(text.contains("runs 1 (1 poll commits)"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_json_summary_carries_the_same_numbers() {
    let dir = scratch("json");
    let path = dir.join("trace.json");
    fs::write(&path, TRACE).expect("fixture writes");
    let out = Command::new(xtask_bin())
        .args(["trace", &path.display().to_string(), "--json"])
        .output()
        .expect("xtask runs");
    assert!(out.status.success(), "trace --json exits 0");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("\"schema\":\"smelt.trace.summary.v1\""),
        "{text}"
    );
    assert!(text.contains("\"generation\":7"), "{text}");
    assert!(text.contains("\"rebuilt\":1"), "{text}");
    assert!(text.contains("\"poll_commits\":1"), "{text}");
    assert!(
        text.contains("\"phase\":\"content_hash\",\"us\":900"),
        "{text}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_or_foreign_file_exits_one_naming_the_path() {
    let dir = scratch("missing");
    let missing = dir.join("nope.json");
    let out = Command::new(xtask_bin())
        .args(["trace", &missing.display().to_string()])
        .output()
        .expect("xtask runs");
    assert_eq!(out.status.code(), Some(1), "a missing file exits 1");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("nope.json"),
        "the message names the path: {stderr}"
    );

    let foreign = dir.join("other.json");
    fs::write(&foreign, r#"{"schema":"something.else.v1"}"#).expect("fixture writes");
    let out = Command::new(xtask_bin())
        .args(["trace", &foreign.display().to_string()])
        .output()
        .expect("xtask runs");
    assert_eq!(out.status.code(), Some(1), "a foreign schema exits 1");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("smelt.trace.v1"),
        "it names the schema it wanted: {stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
}
