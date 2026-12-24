//! W60 acceptance (`docs/ARCHITECTURE.md` §5, Phase P13): the measured-baseline
//! perf ratchet has teeth.
//!
//! `scripts/perf-ratchet.py` reads a report JSON and `perf/baselines.json`,
//! passes a measurement inside its tolerance band, fails one planted above the
//! band (the control: a deliberately inflated measurement must exit non-zero),
//! fails one inside the band that crosses `floor_max`, reports a row the report
//! does not carry as SKIP, and fails SKIP under `--strict`. The shipped
//! `perf/baselines.json` parses as the documented schema with every pinned
//! field present.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The script every case drives (the real artifact, not a copy).
fn script() -> PathBuf {
    repo_root().join("scripts/perf-ratchet.py")
}

/// The workspace root: `crates/xtask` sits two levels below it.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels below the root")
        .to_path_buf()
}

/// One synthetic baseline row: `du-walk` at 100 ms, 10 % tolerance, optional floor.
fn synthetic_baseline(floor_max: u32) -> String {
    format!(
        r#"{{"schema": "smelt.perf.baselines.v1", "runner_class": "DEV", "rows": [
            {{"id": "du-walk", "command": "synthetic", "commit": "0000", "unit": "ms",
              "baseline_p50": 100.0, "tolerance_pct": 10, "floor_max": {floor_max}, "host": "test"}}]}}"#
    )
}

/// One synthetic canonical report: `du-walk` measured at `value` ms.
fn synthetic_report(value: f64) -> String {
    format!(
        r#"{{"schema": "smelt.perf.report.v1", "rows": [
            {{"id": "du-walk", "value": {value}, "unit": "ms"}}]}}"#
    )
}

/// An empty canonical report: every baseline row is missing.
const EMPTY_REPORT: &str = r#"{"schema": "smelt.perf.report.v1", "rows": []}"#;

/// A fresh scratch directory for one case.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "smelt-w60-perf-ratchet-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the scratch dir");
    dir
}

/// Write `text` to `dir/name` and return the path.
fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, text).expect("write the fixture");
    path
}

/// Run the ratchet over one baseline/report pair.
fn run(baselines: &Path, report: &Path, strict: bool) -> Output {
    let mut command = Command::new("python3");
    command
        .arg(script())
        .arg("--baselines")
        .arg(baselines)
        .arg("--report")
        .arg(report);
    if strict {
        command.arg("--strict");
    }
    command.output().expect("python3 runs the ratchet")
}

/// Stdout as a string for the assertion messages.
fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_measurement_inside_the_tolerance_band_passes() {
    let dir = scratch("pass");
    let baselines = write(&dir, "baselines.json", &synthetic_baseline(0));
    let report = write(&dir, "report.json", &synthetic_report(105.0));
    let output = run(&baselines, &report, true);
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "105 ms is inside 100 ms * 1.10: {text}"
    );
    assert!(text.contains("PASS"), "{text}");
    assert!(text.contains("verdict: clean"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_planted_inflated_measurement_fails() {
    let dir = scratch("inflated");
    let baselines = write(&dir, "baselines.json", &synthetic_baseline(0));
    // 115 ms is 15 % over the 100 ms baseline: past the 10 % band.
    let report = write(&dir, "report.json", &synthetic_report(115.0));
    let output = run(&baselines, &report, false);
    let text = stdout(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "an over-tolerance row exits 1: {text}"
    );
    assert!(text.contains("FAIL"), "{text}");
    assert!(text.contains("over tolerance"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_measurement_inside_tolerance_but_over_the_floor_fails() {
    let dir = scratch("floor");
    let baselines = write(&dir, "baselines.json", &synthetic_baseline(102));
    // 105 ms is inside the 10 % band (limit 110) but over the 102 ms floor.
    let report = write(&dir, "report.json", &synthetic_report(105.0));
    let output = run(&baselines, &report, false);
    let text = stdout(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a floor breach exits 1: {text}"
    );
    assert!(text.contains("over floor_max"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_row_is_a_skip_and_strict_fails_it() {
    let dir = scratch("skip");
    let baselines = write(&dir, "baselines.json", &synthetic_baseline(0));
    let report = write(&dir, "report.json", EMPTY_REPORT);
    let lenient = run(&baselines, &report, false);
    let text = stdout(&lenient);
    assert!(
        lenient.status.success(),
        "a missing row is a SKIP, not a FAIL: {text}"
    );
    assert!(text.contains("SKIP"), "{text}");
    assert!(text.contains("1 skip"), "the verdict counts it: {text}");
    let strict = run(&baselines, &report, true);
    assert_eq!(
        strict.status.code(),
        Some(1),
        "strict turns SKIP into a failure"
    );
    assert!(stdout(&strict).contains("SKIP"), "{}", stdout(&strict));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_shipped_baselines_are_the_documented_schema() {
    let baselines = repo_root().join("perf/baselines.json");
    let check = Command::new("python3")
        .arg("-c")
        .arg(
            "import json, sys
doc = json.load(open(sys.argv[1]))
assert doc['schema'] == 'smelt.perf.baselines.v1', doc['schema']
assert doc['runner_class'] == 'DEV', doc['runner_class']
rows = doc['rows']
assert rows, 'no baseline rows'
for row in rows:
    for key in ('id', 'command', 'commit', 'unit', 'baseline_p50', 'tolerance_pct', 'host'):
        assert key in row, (row.get('id'), key)
    assert len(row['commit']) == 40, row['id']
    assert row['baseline_p50'] > 0, row['id']
    assert 'floor_max' in row, row['id']",
        )
        .arg(&baselines)
        .output()
        .expect("python3 validates the shipped baselines");
    assert!(
        check.status.success(),
        "perf/baselines.json failed its schema check: {}",
        String::from_utf8_lossy(&check.stderr)
    );
}
