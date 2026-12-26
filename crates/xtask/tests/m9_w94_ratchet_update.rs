//! W94 acceptance: `scripts/perf-ratchet.py --update-baselines REPORT` is the
//! safe re-baseline path.
//!
//! A same-host update rewrites `baseline_p50`, `commit` and `host` and keeps
//! the row's tolerance, floor and notes; a host change is refused without
//! `--host-change` (leaving the file untouched) and accepted with it; a
//! measurement crossing `floor_max` raises the floor to 1.5x the measured p50
//! and says so in the row's notes; a report row missing from the baselines is
//! reported but not added unless `--add-new`; and baseline rows absent from
//! the report stay untouched and are named in the output.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const OLD_COMMIT: &str = "1111111111111111111111111111111111111111";
const NEW_COMMIT: &str = "2222222222222222222222222222222222222222";
const HOST: &str = "test-host";
const OTHER_HOST: &str = "other-host";

fn script() -> PathBuf {
    repo_root().join("scripts/perf-ratchet.py")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels below the root")
        .to_path_buf()
}

fn row(id: &str, p50: f64, floor_max: u32, notes: &str) -> String {
    format!(
        r#"{{"id": "{id}", "command": "synthetic {id}", "commit": "{OLD_COMMIT}",
          "unit": "ms", "baseline_p50": {p50}, "tolerance_pct": 25,
          "floor_max": {floor_max}, "host": "{HOST}", "notes": "{notes}"}}"#
    )
}

fn baselines(host: &str, rows: &[String]) -> String {
    format!(
        r#"{{"schema": "smelt.perf.baselines.v1", "host": "{host}",
          "commit": "{OLD_COMMIT}", "rows": [{}]}}"#,
        rows.join(",")
    )
}

fn measured(id: &str, value: f64) -> String {
    format!(r#"{{"id": "{id}", "value": {value}, "unit": "ms"}}"#)
}

fn report(host: &str, rows: &[String]) -> String {
    format!(
        r#"{{"schema": "smelt.perf.report.v1", "commit": "{NEW_COMMIT}",
          "host": "{host}", "rows": [{}]}}"#,
        rows.join(",")
    )
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "smelt-w94-ratchet-update-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the scratch dir");
    dir
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, text).expect("write the fixture");
    path
}

fn update(baselines: &Path, report: &Path, extra: &[&str]) -> Output {
    let mut command = Command::new("python3");
    command
        .arg(script())
        .arg("--baselines")
        .arg(baselines)
        .arg("--update-baselines")
        .arg(report);
    for flag in extra {
        command.arg(flag);
    }
    command.output().expect("python3 runs the ratchet")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn check(path: &Path, script_body: &str) {
    let check = Command::new("python3")
        .arg("-c")
        .arg(script_body)
        .arg(path)
        .output()
        .expect("python3 validates the rewritten baselines");
    assert!(
        check.status.success(),
        "baselines check failed: {}\n{}",
        stdout(&check),
        stderr(&check)
    );
}

#[test]
fn a_same_host_update_rewrites_the_row_and_keeps_the_fields() {
    let dir = scratch("same-host");
    let baselines_path = write(
        &dir,
        "baselines.json",
        &baselines(HOST, &[row("du-walk", 100.0, 500, "keep me")]),
    );
    let report_path = write(
        &dir,
        "report.json",
        &report(HOST, &[measured("du-walk", 105.3)]),
    );
    let output = update(&baselines_path, &report_path, &[]);
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "a same-host update succeeds: {text}\n{}",
        stderr(&output)
    );
    assert!(
        text.contains("baseline_p50"),
        "reports the p50 change: {text}"
    );
    assert!(text.contains("105.3"), "{text}");
    check(
        &baselines_path,
        &format!(
            "import json, sys
doc = json.load(open(sys.argv[1]))
assert doc['host'] == '{HOST}', doc['host']
row = doc['rows'][0]
assert row['id'] == 'du-walk', row
assert row['baseline_p50'] == 105.3, row
assert row['commit'] == '{NEW_COMMIT}', row
assert row['host'] == '{HOST}', row
assert row['tolerance_pct'] == 25, row
assert row['floor_max'] == 500, row
assert row['notes'] == 'keep me', row
assert row['command'] == 'synthetic du-walk', row
assert row['unit'] == 'ms', row"
        ),
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_host_change_is_refused_without_the_flag_and_accepted_with_it() {
    let dir = scratch("host-change");
    let initial = baselines(HOST, &[row("du-walk", 100.0, 500, "keep me")]);
    let baselines_path = write(&dir, "baselines.json", &initial);
    let report_path = write(
        &dir,
        "report.json",
        &report(OTHER_HOST, &[measured("du-walk", 104.0)]),
    );
    let refused = update(&baselines_path, &report_path, &[]);
    let refused_text = stdout(&refused);
    assert!(
        !refused.status.success(),
        "a host change is refused: {refused_text}"
    );
    assert!(
        refused_text.contains("refusing to write"),
        "names the refusal: {refused_text}"
    );
    assert_eq!(
        fs::read_to_string(&baselines_path).expect("read baselines"),
        initial,
        "a refused update must not touch the file"
    );
    let accepted = update(&baselines_path, &report_path, &["--host-change"]);
    let accepted_text = stdout(&accepted);
    assert!(
        accepted.status.success(),
        "a host change is accepted with --host-change: {accepted_text}\n{}",
        stderr(&accepted)
    );
    assert!(accepted_text.contains(HOST), "{accepted_text}");
    assert!(accepted_text.contains(OTHER_HOST), "{accepted_text}");
    check(
        &baselines_path,
        &format!(
            "import json, sys
doc = json.load(open(sys.argv[1]))
assert doc['host'] == '{OTHER_HOST}', doc['host']
row = doc['rows'][0]
assert row['host'] == '{OTHER_HOST}', row
assert row['baseline_p50'] == 104.0, row
assert row['commit'] == '{NEW_COMMIT}', row"
        ),
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_row_crossing_its_floor_raises_the_floor_and_notes_it() {
    let dir = scratch("floor");
    let baselines_path = write(
        &dir,
        "baselines.json",
        &baselines(HOST, &[row("du-walk", 100.0, 102, "old note")]),
    );
    let report_path = write(
        &dir,
        "report.json",
        &report(HOST, &[measured("du-walk", 105.0)]),
    );
    let output = update(&baselines_path, &report_path, &[]);
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "the floor raise update succeeds: {text}\n{}",
        stderr(&output)
    );
    assert!(
        text.contains("floor_max"),
        "reports the floor raise: {text}"
    );
    check(
        &baselines_path,
        "import json, sys
doc = json.load(open(sys.argv[1]))
row = doc['rows'][0]
assert row['baseline_p50'] == 105.0, row
assert row['floor_max'] == 157.5, row
assert row['floor_max'] > row['baseline_p50'], row
assert row['tolerance_pct'] == 25, row
notes = row['notes']
assert 'old note' in notes, notes
assert 'floor_max raised' in notes and '1.5x' in notes, notes",
    );
    assert!(
        text.contains("1.5"),
        "the output explains the floor multiple: {text}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_report_row_missing_from_the_baselines_is_reported_not_added_until_add_new() {
    let dir = scratch("add-new");
    let baselines_path = write(
        &dir,
        "baselines.json",
        &baselines(HOST, &[row("du-walk", 100.0, 500, "keep me")]),
    );
    let report_path = write(
        &dir,
        "report.json",
        &report(
            HOST,
            &[measured("du-walk", 101.0), measured("brand-new", 12.3)],
        ),
    );
    let plain = update(&baselines_path, &report_path, &[]);
    let plain_text = stdout(&plain);
    assert!(
        plain.status.success(),
        "a report-only row is reported, not an error: {plain_text}\n{}",
        stderr(&plain)
    );
    assert!(plain_text.contains("brand-new"), "{plain_text}");
    assert!(
        plain_text.contains("not added"),
        "the output says the row was not added: {plain_text}"
    );
    assert!(
        plain_text.contains("--add-new"),
        "the output names the flag: {plain_text}"
    );
    check(
        &baselines_path,
        "import json, sys
doc = json.load(open(sys.argv[1]))
ids = [row['id'] for row in doc['rows']]
assert ids == ['du-walk'], ids
row = doc['rows'][0]
assert row['baseline_p50'] == 101.0, row",
    );
    let added = update(&baselines_path, &report_path, &["--add-new"]);
    let added_text = stdout(&added);
    assert!(
        added.status.success(),
        "--add-new adds the row: {added_text}\n{}",
        stderr(&added)
    );
    assert!(added_text.contains("brand-new"), "{added_text}");
    assert!(added_text.contains("added row"), "{added_text}");
    check(
        &baselines_path,
        &format!(
            "import json, sys
doc = json.load(open(sys.argv[1]))
rows = {{row['id']: row for row in doc['rows']}}
assert set(rows) == {{'du-walk', 'brand-new'}}, rows.keys()
new = rows['brand-new']
assert new['baseline_p50'] == 12.3, new
assert new['unit'] == 'ms', new
assert new['commit'] == '{NEW_COMMIT}', new
assert new['host'] == '{HOST}', new
assert new['tolerance_pct'] == 10.0, new
assert new['floor_max'] == 0, new
assert 'added' in new['notes'], new"
        ),
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn baseline_rows_absent_from_the_report_stay_untouched_and_are_named() {
    let dir = scratch("absent");
    let initial_replay = row("replay", 216.925, 1500, "replay note");
    let baselines_path = write(
        &dir,
        "baselines.json",
        &baselines(
            HOST,
            &[
                row("du-walk", 100.0, 500, "keep me"),
                initial_replay.clone(),
            ],
        ),
    );
    let report_path = write(
        &dir,
        "report.json",
        &report(HOST, &[measured("du-walk", 101.0)]),
    );
    let output = update(&baselines_path, &report_path, &[]);
    let text = stdout(&output);
    assert!(
        output.status.success(),
        "the update succeeds with an absent row: {text}\n{}",
        stderr(&output)
    );
    assert!(
        text.contains("unchanged (absent from report): replay"),
        "the output names the untouched row: {text}"
    );
    check(
        &baselines_path,
        &format!(
            "import json, sys
doc = json.load(open(sys.argv[1]))
rows = {{row['id']: row for row in doc['rows']}}
assert set(rows) == {{'du-walk', 'replay'}}, rows.keys()
replay = rows['replay']
assert replay['baseline_p50'] == 216.925, replay
assert replay['commit'] == '{OLD_COMMIT}', replay
assert replay['notes'] == 'replay note', replay
assert rows['du-walk']['baseline_p50'] == 101.0, rows"
        ),
    );
    let _ = fs::remove_dir_all(&dir);
}
