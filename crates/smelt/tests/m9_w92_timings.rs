//! W92 acceptance: `smelt build --timings [FILE]`, the self-contained HTML
//! timing report.
//!
//! The report renders the total wall, one bar per unit (its wall and
//! whether it was reused or rebuilt), and one bar per phase row, with no
//! external requests and no scripts. Untrusted strings (crate names from
//! manifests) are escaped, and the normal text/JSON answer is unchanged
//! when `--timings` is passed.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`).
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::stats::PhaseRow;
use smelt_cas::{Key, Profile, TargetKind};
use smelt_driver::{BuildReport, SchedTrace, UnitOutcome};

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-m9-w92-timings-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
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

fn run_at(dir: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

#[test]
fn timings_writes_the_default_file_with_units_and_phase_rows() {
    let dir = scratch("default");
    copy_fixture_into(&dir);
    let (_, stderr, code) = run_at(&dir, &["build", "--timings"]);
    assert_eq!(code, Some(0), "build --timings failed: {stderr}");
    let report_path = dir.join("smelt-timings.html");
    assert!(report_path.is_file(), "the default timing file is written");
    let html = fs::read_to_string(&report_path).unwrap();

    assert!(html.contains("<!DOCTYPE html>"), "{html}");
    assert!(html.contains("total wall"), "{html}");
    assert!(html.contains("liba"), "unit names appear: {html}");
    assert!(html.contains("libb"), "unit names appear: {html}");
    assert!(
        html.contains("rebuilt") || html.contains("reused"),
        "each unit reports its state: {html}"
    );
    assert!(html.contains("Units"), "units section: {html}");
    assert!(html.contains("Phases"), "phases section: {html}");
    assert!(
        html.contains("units_reused") || html.contains("session_wall"),
        "phase rows appear: {html}"
    );
    assert!(
        !html.contains("<script"),
        "no scripts in the report: {html}"
    );
    assert!(
        !html.contains("http://") && !html.contains("https://"),
        "no external requests in the report: {html}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn timings_writes_to_the_named_file_and_keeps_the_json_answer() {
    let dir = scratch("named");
    copy_fixture_into(&dir);
    let (stdout, stderr, code) = run_at(
        &dir,
        &["build", "--json", "--timings", "custom/timings.html"],
    );
    assert_eq!(code, Some(0), "build --json --timings failed: {stderr}");
    let report_path = dir.join("custom/timings.html");
    assert!(report_path.is_file(), "the named timing file is written");
    let html = fs::read_to_string(&report_path).unwrap();
    assert!(html.contains("liba") && html.contains("libb"), "{html}");

    let value = smelt::json::JsonValue::parse(stdout.trim_end())
        .expect("the JSON answer still prints as one object");
    assert_eq!(
        value
            .get("command")
            .and_then(smelt::json::JsonValue::as_str),
        Some("build")
    );
    assert_eq!(
        value
            .get("units")
            .and_then(smelt::json::JsonValue::as_array)
            .map(<[smelt::json::JsonValue]>::len),
        Some(2)
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn planted_crate_name_with_html_metacharacters_is_escaped() {
    let payload = "<script>alert(\"x&y\"')</script>";
    let report = BuildReport {
        generation: 1,
        trace: SchedTrace::default(),
        already_built: false,
        units: vec![UnitOutcome {
            package: payload.to_owned(),
            name: payload.to_owned(),
            profile: Profile::Dev,
            kind: TargetKind::Lib,
            rlib: PathBuf::from("libx.rlib"),
            output_key: Key::from_bytes([0; 32]),
            rebuilt: true,
        }],
        build_scripts: Vec::new(),
        proc_macros: Vec::new(),
        phases: vec![PhaseRow {
            phase: "phase<&>\"'",
            us: 1_000,
            bytes: 10,
            count: 1,
        }],
    };
    let html = smelt::timings::render(Path::new("/tmp/root<script>"), &report);
    assert!(
        !html.contains("<script>alert"),
        "the planted name is not injected raw: {html}"
    );
    assert!(
        html.contains("&lt;script&gt;alert(&quot;x&amp;y&quot;&#39;)&lt;/script&gt;"),
        "the planted name is escaped: {html}"
    );
    assert!(
        html.contains("/tmp/root&lt;script&gt;"),
        "the attacked root is escaped: {html}"
    );
    assert!(
        html.contains("phase&lt;&amp;&gt;&quot;&#39;"),
        "the phase name is escaped: {html}"
    );
}

#[test]
fn plain_build_answer_is_unchanged_when_timings_is_passed() {
    let plain = scratch("plain");
    copy_fixture_into(&plain);
    let (plain_stdout, plain_stderr, plain_code) = run_at(&plain, &["build"]);
    assert_eq!(plain_code, Some(0), "plain build failed: {plain_stderr}");

    let timed = scratch("timed");
    copy_fixture_into(&timed);
    let (timed_stdout, timed_stderr, timed_code) = run_at(&timed, &["build", "--timings"]);
    assert_eq!(timed_code, Some(0), "timed build failed: {timed_stderr}");
    assert!(timed.join("smelt-timings.html").is_file());

    let normalize = |text: &str, root: &Path| text.replace(&root.display().to_string(), "<root>");
    assert_eq!(
        normalize(&plain_stdout, &plain),
        normalize(&timed_stdout, &timed),
        "the text answer is unchanged by --timings"
    );
    fs::remove_dir_all(&plain).unwrap();
    fs::remove_dir_all(&timed).unwrap();
}
