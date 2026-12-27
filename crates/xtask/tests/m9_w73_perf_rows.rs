//! W73 acceptance: the measured perf ratchet covers six rows.
//!
//! `perf/baselines.json` pins the three W60 rows plus the three W73 rows
//! (`replay`, `test-noop`, `wrap-hit`). The shipped document must carry all
//! six with the documented fields and a positive baseline. The ratchet's
//! planted self-test must pass, and a report measured fresh through
//! `scripts/perf-measure.py` must pass the ratchet for the three new rows.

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

fn baselines_path() -> PathBuf {
    repo_root().join("perf/baselines.json")
}

fn measure_script() -> PathBuf {
    repo_root().join("scripts/perf-measure.py")
}

fn ratchet_script() -> PathBuf {
    repo_root().join("scripts/perf-ratchet.py")
}

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("smelt-w73-perf-rows-{}-{name}", std::process::id()));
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
fn the_shipped_baselines_pin_all_six_rows() {
    let check = Command::new("python3")
        .arg("-c")
        .arg(
            "import json, sys
doc = json.load(open(sys.argv[1]))
assert doc['schema'] == 'smelt.perf.baselines.v1', doc['schema']
assert doc['runner_class'] == 'DEV', doc['runner_class']
rows = {row['id']: row for row in doc['rows']}
expected = ['du-walk', 'build-noop', 'bounds:no-op-rebuild', 'replay', 'test-noop', 'wrap-hit']
missing = [row_id for row_id in expected if row_id not in rows]
assert not missing, 'missing rows: %r' % missing
for row_id in expected:
    row = rows[row_id]
    for key in ('id', 'command', 'commit', 'unit', 'baseline_p50', 'tolerance_pct', 'floor_max', 'host'):
        assert key in row, (row_id, key)
    assert len(row['commit']) == 40, row_id
    assert row['baseline_p50'] > 0, row_id
    assert row['unit'] in ('ms', 'us'), row_id
for row_id in ('replay', 'test-noop', 'wrap-hit'):
    assert rows[row_id]['unit'] == 'ms', row_id
    assert rows[row_id]['host'] == doc['host'], row_id",
        )
        .arg(baselines_path())
        .output()
        .expect("python3 validates the shipped baselines");
    assert!(
        check.status.success(),
        "perf/baselines.json failed its W73 check: {}",
        stderr(&check)
    );
}

#[test]
fn the_ratchet_self_test_passes() {
    let output = Command::new("python3")
        .arg(ratchet_script())
        .arg("--self-test")
        .output()
        .expect("python3 runs the ratchet self-test");
    assert!(
        output.status.success(),
        "perf-ratchet.py --self-test failed: {}\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        stdout(&output).contains("self-test"),
        "the self-test prints its planted controls: {}",
        stdout(&output)
    );
}

#[test]
fn a_freshly_measured_report_passes_the_ratchet() {
    let bin = smelt_bin();
    assert!(
        bin.is_file(),
        "the smelt binary is missing at {} (build it or set SMELT_BIN)",
        bin.display()
    );
    let dir = scratch("fresh");
    let report = dir.join("report.json");
    let measured = Command::new("python3")
        .arg(measure_script())
        .arg("--only")
        .arg("replay")
        .arg("--only")
        .arg("test-noop")
        .arg("--only")
        .arg("wrap-hit")
        .arg("--out")
        .arg(&report)
        .env("SMELT_BIN", &bin)
        .output()
        .expect("python3 runs the measurement script");
    assert!(
        measured.status.success(),
        "perf-measure.py failed: {}\n{}",
        stdout(&measured),
        stderr(&measured)
    );
    // The baselines are pinned on one host and measured with one binary:
    // the PASS verdict only binds there. A different host (a CI runner, a
    // debug build) still proves the measurement ran and the report landed.
    let baselines =
        std::fs::read_to_string(repo_root().join("perf/baselines.json")).expect("read baselines");
    let pinned = baselines
        .split("\"host\"")
        .nth(1)
        .and_then(|rest| rest.split('"').nth(1))
        .expect("the baselines name their host")
        .to_owned();
    let reported = std::fs::read_to_string(&report).expect("read the report");
    if !reported.contains(&format!("\"{pinned}\"")) {
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    let ratchet = Command::new("python3")
        .arg(ratchet_script())
        .arg("--report")
        .arg(&report)
        .output()
        .expect("python3 runs the ratchet over the fresh report");
    let text = stdout(&ratchet);
    assert!(
        ratchet.status.success(),
        "the fresh report failed the ratchet: {text}\n{}",
        stderr(&ratchet)
    );
    for row_id in ["replay", "test-noop", "wrap-hit"] {
        let line = text
            .lines()
            .find(|line| line.starts_with(row_id))
            .unwrap_or_else(|| panic!("the ratchet table names {row_id}: {text}"));
        assert!(line.contains("PASS"), "{row_id} did not pass: {line}");
    }
    let _ = fs::remove_dir_all(&dir);
}
