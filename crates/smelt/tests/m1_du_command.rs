//! M1 acceptance: the `smelt du` command.
//!
//! Row M1 of `docs/ARCHITECTURE.md` §4.2 lists three deliverable nouns: the
//! chunk tier, the `CoW` restore ladder, and `smelt du`. The first two live in
//! `smelt-cas` (`tests/m1_chunk_restore_du.rs` pins their gate); the third is
//! the CLI command, the noun this file pins. §1.4 `smelt du [dir]`:
//!
//! > "walk target dirs; ... Report logical vs on-disk, and dedup savings.
//! >  Counts shared clones ONCE."
//!
//! The tests invoke the real binary (`CARGO_BIN_EXE_smelt`) and parse its
//! report, not a mirror of it: the command must parse argv, walk the
//! fixture, and print the exact byte counts.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// A report line of the form `label: <human> (<n> B)` or a bare `label: <n>`.
fn bytes_of(report: &str, label: &str) -> Option<u64> {
    report.lines().find_map(|line| {
        let (head, tail) = line.split_once(':')?;
        if head.trim() != label {
            return None;
        }
        // A bare count ("files:  3") parses whole; a byte count hides in
        // "(<n> B)" after the human figure.
        if let Ok(bare) = tail.trim().parse() {
            return Some(bare);
        }
        let marker = " B)";
        let start = tail.find('(')? + 1;
        let end = tail.find(marker)?;
        tail[start..end].trim().parse().ok()
    })
}

fn fixture_dir(label: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-m1-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn run(args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .args(args)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

const MIB: u64 = 1024 * 1024;

#[test]
fn du_reports_logical_on_disk_and_savings() {
    // A 1 MiB artifact, a hardlinked clone of it (the "shared clone" of the
    // plan text), and one unique small file: logical sees three artifacts,
    // on-disk must count the clone's storage once.
    let dir = fixture_dir("report");
    let big = dir.join("libbig.rlib");
    fs::write(&big, vec![7_u8; usize::try_from(MIB).unwrap_or(0)]).unwrap();
    fs::hard_link(&big, dir.join("libbig-copy.rlib")).unwrap();
    let small = dir.join("app");
    fs::write(&small, vec![1_u8; 4096]).unwrap();

    let (stdout, stderr, code) = run(&["du", &dir.display().to_string()]);
    assert_eq!(code, Some(0), "du failed: {stderr}");

    let logical = bytes_of(&stdout, "logical").expect("logical line");
    let on_disk = bytes_of(&stdout, "on-disk").expect("on-disk line");
    let shared = bytes_of(&stdout, "shared").expect("shared line");
    let files = bytes_of(&stdout, "files").expect("files line");

    assert_eq!(files, 3, "one regular file per path");
    assert_eq!(logical, 2 * MIB + 4096, "every path's size counted");
    assert!(on_disk <= logical, "on-disk storage never exceeds logical");
    assert_eq!(
        shared,
        logical - on_disk,
        "savings decompose exactly: shared == logical - on-disk"
    );
    assert!(
        shared >= MIB,
        "the clone's storage is counted ONCE (shared >= 1 MiB)"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn du_of_a_unique_tree_reports_no_savings() {
    // Two unrelated files: nothing shares, so on-disk tracks logical and the
    // savings line reports the truth (no dedup), never zero invented.
    let dir = fixture_dir("unique");
    let a = dir.join("a.bin");
    let b = dir.join("b.bin");
    fs::write(&a, vec![3_u8; usize::try_from(4 * MIB).unwrap_or(0)]).unwrap();
    fs::write(&b, vec![5_u8; 8192]).unwrap();

    let (stdout, stderr, code) = run(&["du", &dir.display().to_string()]);
    assert_eq!(code, Some(0), "du failed: {stderr}");

    let logical = bytes_of(&stdout, "logical").expect("logical line");
    let on_disk = bytes_of(&stdout, "on-disk").expect("on-disk line");
    let shared = bytes_of(&stdout, "shared").expect("shared line");
    assert_eq!(logical, 4 * MIB + 8192);
    assert!(on_disk <= logical);
    assert_eq!(shared, logical - on_disk, "exact decomposition");
    assert!(
        shared <= MIB,
        "unrelated files share nothing beyond block rounding"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn du_reports_savings_percent() {
    // The plan: "Report ... dedup savings" — the percent line exists and
    // matches the byte decomposition.
    let dir = fixture_dir("percent");
    let big = dir.join("art");
    fs::write(&big, vec![9_u8; usize::try_from(MIB).unwrap_or(0)]).unwrap();
    fs::hard_link(&big, dir.join("art-clone")).unwrap();

    let (stdout, _, code) = run(&["du", &dir.display().to_string()]);
    assert_eq!(code, Some(0));
    let shared = bytes_of(&stdout, "shared").expect("shared line");
    let logical = bytes_of(&stdout, "logical").expect("logical line");
    let line = stdout
        .lines()
        .find(|line| line.starts_with("savings:"))
        .expect("savings line");
    // The clone halves the tree: the savings percent must be ~50%.
    let percent: f64 = line
        .split_whitespace()
        .find_map(|word| word.strip_suffix('%'))
        .and_then(|word| word.parse().ok())
        .expect("savings percent");
    let expected = f64::from(u32::try_from(shared * 100 / logical.max(1)).unwrap_or(u32::MAX));
    assert!(
        (percent - expected).abs() < 1.0,
        "savings {percent}% ~ {expected}%"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn du_defaults_to_the_working_directory() {
    // §1.4: `smelt du [dir]` — the dir is optional; omitted means here.
    let dir = fixture_dir("default");
    fs::write(dir.join("x"), b"payload").unwrap();

    let (stdout, stderr, code) = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("du")
        .current_dir(&dir)
        .output()
        .map(|out| {
            (
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
                out.status.code(),
            )
        })
        .unwrap();
    assert_eq!(code, Some(0), "du failed: {stderr}");
    let files = bytes_of(&stdout, "files").expect("files line");
    assert_eq!(files, 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn du_on_a_missing_dir_fails_with_an_error_line() {
    let missing = "/nonexistent-smelt-du-target";
    let (_, stderr, code) = run(&["du", missing]);
    assert_ne!(code, Some(0), "a missing dir must fail");
    assert!(
        stderr.contains("error:"),
        "an error line is printed: {stderr}"
    );
    assert!(
        stderr.contains(missing),
        "the failing path is named: {stderr}"
    );
}

#[test]
fn every_command_is_real_no_refusal_remains() {
    // §1.1 gives the CLI seven commands; M1 landed `du`, M2 slice 1 landed
    // `build` and `why`, W20 landed `run` (M3), W24 landed `gc` (M4), W27
    // landed `test` (M5), and W30 landed `watch` (M6). No command is
    // pending any more: none names a roadmap row, so none can refuse
    // instead of running.
    for name in ["build", "run", "test", "watch", "why", "du", "gc"] {
        let command = smelt::cli::parse(&[std::ffi::OsString::from("smelt"), name.into()])
            .unwrap_or_else(|error| panic!("`{name}` parses: {error}"));
        assert_eq!(
            command.roadmap_row(),
            None,
            "{name} is real: it does not name a pending row"
        );
    }
}

#[test]
fn unknown_command_prints_the_command_list() {
    let (_, stderr, code) = run(&["nonsense"]);
    assert_ne!(code, Some(0));
    for expected in ["build", "run", "test", "watch", "why", "du", "gc"] {
        assert!(
            stderr.contains(expected),
            "command list mentions {expected}: {stderr}"
        );
    }
}

#[test]
fn help_lists_the_plan_seven_commands() {
    // §1.1: "commands: build run test watch why du gc".
    let (stdout, _, code) = run(&["--help"]);
    assert_eq!(code, Some(0));
    for expected in ["build", "run", "test", "watch", "why", "du", "gc"] {
        assert!(stdout.contains(expected), "help lists {expected}: {stdout}");
    }
}
