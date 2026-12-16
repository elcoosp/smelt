//! W20 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3) — the `smelt run`
//! command's cold path, quoted from the plan:
//!
//! > "**W20 · `smelt run`: cold + hot-reload loop · L · deps: W17, W18.**
//! >  Deliverables: `smelt run` cold path (load image, exec); watch→driver→
//! >  codegen→image hot-patch loop; running child sees new code without
//! >  restart.
//! >  Acceptance: `cargo run -p xtask -- gate g3` — `run` output == `build`
//! >  output on CORPUS-2 fixture; edit a function body while running ⇒ new
//! >  behavior observed in the child within the patch budget.
//! >  Control: publish without GOT release store ⇒ child must not see
//! >  half-patched code (DST)."
//!
//! This file pins the first acceptance clause. The reading a build engine
//! admits: the run command drives the very same §1.4 build lifecycle the
//! `build` command drives — its report's unit rows are `smelt build`'s on
//! the same fixture (the §2.1 flags group legitimately changes only the
//! output keys, because the forge emit needs the W12 acceptance's
//! `-Cdebug-assertions=no`) — and then the run's *program output* is the
//! image executing what the build emitted: the executed answers are the
//! values the CORPUS-2 fixture encodes (liba's `anchor` is 17, libb's
//! `doubled` is 34, the same semantics the W16 acceptance executes through
//! the GOT trampolines).
//!
//! The tests invoke the real `smelt` binary (`CARGO_BIN_EXE_smelt`), which
//! spawns real `smelt-driver worker` processes and loads the real plugin
//! dylib; the fixture's machine code executes only where it executes (the
//! §6 lane convention: x86-64 words on the Linux x86-64 lane, `AArch64`
//! words on the macOS arm64 lane, honestly unexecuted elsewhere).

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

use std::path::{Path, PathBuf};
use std::process::Command;

/// The scratch tree both commands drive: the run command first (it builds
/// its own driver/plugin coordinator pieces on demand), then the build
/// command over the same fixture content.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-run-w20-{name}-{}", std::process::id()));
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

/// The real CLI edge: `smelt <command>` in `dir`, stdout captured. INV-07:
/// the acceptance exercises the command surface, not a mirror of it.
fn cli(command: &str, dir: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg(command)
        .current_dir(dir)
        .output()
        .expect("the smelt binary spawns");
    assert!(
        output.status.success(),
        "`smelt {command}` must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("the report is UTF-8")
}

/// One parsed unit row: the fields the two commands must agree on. The
/// output key is deliberately absent — the §2.1 flags group folds the
/// forge emit's `-Cdebug-assertions=no` into unit identity, so the keys
/// are different builds' keys by design.
#[derive(Debug, PartialEq, Eq)]
struct UnitRow {
    package: String,
    name: String,
    profile: String,
    status: String,
    rlib_file: String,
    /// The unit's target kind (`lib`, or W37's `bin`).
    kind: String,
}

/// Parse the report's `units:` section — the line format both commands
/// render (W37's kind-aware spelling: `  pkg name (kind profile): rlib
/// [status] key`).
fn unit_rows(report: &str) -> Vec<UnitRow> {
    let mut rows = Vec::new();
    for line in report.lines() {
        let Some(body) = line.strip_prefix("  ") else {
            continue;
        };
        if body.starts_with(char::is_whitespace) || line.starts_with("    ") {
            continue;
        }
        let mut tokens = body.split_whitespace();
        let Some(package) = tokens.next() else {
            continue;
        };
        let Some(name) = tokens.next() else {
            continue;
        };
        let Some(kind) = tokens.next().and_then(|token| token.strip_prefix('(')) else {
            continue;
        };
        let Some(profile) = tokens.next().and_then(|token| token.strip_suffix("):")) else {
            continue;
        };
        let Some(rlib) = tokens.next() else {
            continue;
        };
        let Some(status) = tokens.next().and_then(|token| {
            token
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
        }) else {
            continue;
        };
        rows.push(UnitRow {
            package: package.to_owned(),
            name: name.to_owned(),
            kind: kind.to_owned(),
            profile: profile.to_owned(),
            status: status.to_owned(),
            rlib_file: Path::new(rlib)
                .file_name()
                .map(std::ffi::OsStr::to_string_lossy)
                .unwrap_or_default()
                .into_owned(),
        });
    }
    rows
}

/// §5 W20, first acceptance clause: "`run` output == `build` output on
/// CORPUS-2 fixture". The run command drives its lifecycle first, then
/// the build command drives the same fixture through the stock path — the
/// run report carries the build lifecycle's unit answer (the same units,
/// profiles, and rebuild decisions) and then executes the emitted ingots,
/// the fixture's canonical 17 and 34.
#[test]
fn the_run_command_answers_the_build_and_executes_the_fixture() {
    let dir = scratch("run-and-build");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    );

    let run_report = cli("run", &dir);
    let run_units = unit_rows(&run_report);
    assert_eq!(run_units.len(), 2, "CORPUS-2 has two lib units");
    assert!(run_report.contains("generation"), "the run commits too");
    assert!(
        run_report.contains("image:"),
        "the run report carries the image section"
    );

    let build_report = cli("build", &dir);
    let build_units = unit_rows(&build_report);
    assert!(
        build_report.contains("generation"),
        "the build commits a generation"
    );

    // The build lifecycle's answer is the same answer the build command
    // gives on the same fixture content — same units, same profiles, same
    // rebuild decisions, same target kinds. The ARTIFACT shape is the one
    // field the two commands legitimately differ on since W46's covered
    // gate: the run lifecycle compiles with the forge emit's
    // `-Cdebug-assertions=no` (the §2.1 flags group), every body of this
    // fixture is inside the D-04 v1 subset there, and the linked ingots are
    // the artifact of record; the build command's default flags leave the
    // overflow-checked `*` in `libb::doubled` outside the subset, that crate
    // falls back to stock honestly, and the demand propagation keeps `liba`
    // on the stock path too (its rlib is a live consumer demand). Both
    // shapes are asserted explicitly — the run's ingot-link artifact of
    // record AND the build's measured stock fallback — so a regression in
    // either direction fails here.
    assert_eq!(
        run_units.len(),
        build_units.len(),
        "run drives the same unit graph"
    );
    for (ran, built) in run_units.iter().zip(build_units.iter()) {
        let shape = |row: &UnitRow| {
            (
                row.package.clone(),
                row.name.clone(),
                row.profile.clone(),
                row.status.clone(),
                row.kind.clone(),
            )
        };
        assert_eq!(
            shape(ran),
            shape(built),
            "the unit answer is the build command's"
        );
    }
    for unit in &run_units {
        assert!(
            unit.rlib_file.ends_with(".ingot-link"),
            "the covered gate's artifact of record is the ingot link: {unit:?}"
        );
    }
    for unit in &build_units {
        assert!(
            // The gate-debt fix (the 2026-12-15 clippy leg): the pedantic
            // extension-comparison lint reads `ends_with(".rlib")` as a
            // case-sensitive extension compare — the read goes through the
            // Path extension API instead (the m9_multiversion precedent).
            std::path::Path::new(&unit.rlib_file)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rlib")),
            "the default-flags build keeps the measured stock fallback: {unit:?}"
        );
    }

    // The run's program output: the image executes the fixture's values.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        assert!(
            run_report.contains("-> 17"),
            "liba's anchor executes 17 through the GOT: {run_report}"
        );
        assert!(
            run_report.contains("-> 34"),
            "libb's doubled executes 34 through the GOT trampoline: {run_report}"
        );
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        assert!(
            run_report.contains("not executed on this host"),
            "an unexecutable lane is reported honestly: {run_report}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
