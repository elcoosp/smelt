//! W36 acceptance (`docs/ARCHITECTURE.md` §5, Phase P8) — the registry
//! closure for normal dependencies, quoted from the plan order:
//!
//! > "Deliverables: schedule() admits external lib units; ingest_sources
//! >  resolves their trees via decide_registry_source against the local
//! >  cargo registry cache (recursive closure, version-pinned, honest
//! >  refusal when the cache lacks the exact version — never vendored
//! >  guesses, never network).
//! >  Acceptance: a fixture workspace whose lock pins real registry
//! >  crates (fixture cache layout, as m7_registry_build_dep.rs does)
//! >  builds cold, no-ops warm, and rebuilds exactly the edited unit; a
//! >  cache-miss refuses with the package named; planted control:
//! >  serving a neighboring version is detected. Run `xtask corpus rg` +
//! >  the closure ruling and record honestly what still refuses (bins,
//! >  proc-macros, features are W37+/known boundaries — name them, do
//! >  not fake them)."
//!
//! The real seam is the resolver the §3.2 build-dep half already drives
//! (`decide_registry_source`, the sans-IO decision core beside the real
//! cache walk) — the normal-dep path wires it into `ingest_sources`, so a
//! member crate's `[dependencies]` carries a version-only registry request
//! and the lock's pinned rows resolve from the cache cargo already
//! extracted. The recursion is the graph's own: a resolved crate's own
//! registry deps are scheduled lib units the lock's edges reach, resolved
//! the same way. The local cache carries `libc 0.2.191`, `cc 1.13.0`, and
//! `shlex 2.0.1` exactly as the m7 fixtures assume — the workspace build
//! warms it.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_driver::{BuildRequest, DriverError, run_build};

/// The fixture: one member `reglib` whose `[dependencies]` carries two
/// version-only registry requests — `cc` (whose own registry dep `shlex`
/// makes the closure depth-2) and `libc`.
const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"reglib\"]\nresolver = \"2\"\n";

const REGLIB_MANIFEST: &str = "\
[package]\nname = \"reglib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ncc = \"1.13\"\nlibc = \"0.2\"\n";

/// The member uses both registry crates for real: `cc` binds the compile
/// configuration the crate graph links (its closure reaches `shlex`,
/// `find-msvc-tools`, and `jobserver` through the lock's edges), `libc`
/// binds the platform constant.
const REGLIB_LIB: &str = "\
pub fn build_config() -> cc::Build {
    let mut config = cc::Build::new();
    config
        .opt_level(0)
        .warnings(false);
    config
}

pub fn stdin_is_zero() -> bool {
    libc::STDIN_FILENO == 0
}
";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m8-registry-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_fixture(dir: &Path) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let pkg = dir.join("reglib");
    fs::create_dir_all(pkg.join("src")).unwrap();
    fs::write(pkg.join("Cargo.toml"), REGLIB_MANIFEST).unwrap();
    fs::write(pkg.join("src/lib.rs"), REGLIB_LIB).unwrap();
    let generated =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .status()
            .expect("cargo resolves the fixture lockfile");
    assert!(generated.success(), "the fixture lockfile resolves offline");
}

/// Rewrite the `libc` row of `dir`'s lockfile to pin `pinned` — a version
/// the local cache does not carry — keeping the registry source row (the
/// same repin shape `m7_registry_build_dep.rs` plants).
fn repin_libc(dir: &Path, pinned: &str) {
    let lock_path = dir.join("Cargo.lock");
    let lock = fs::read_to_string(&lock_path).unwrap();
    let repinned_line = format!("version = \"{pinned}\"\n");
    let mut out = String::new();
    let mut in_libc_row = false;
    let mut repinned = false;
    for line in lock.lines() {
        if line == "[[package]]" {
            in_libc_row = false;
        }
        if line.trim() == "name = \"libc\"" {
            in_libc_row = true;
        }
        if in_libc_row && line.trim_start().starts_with("version =") {
            out.push_str(&repinned_line);
            repinned = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    assert!(repinned, "the lock carries a libc row to repin");
    fs::write(&lock_path, out).unwrap();
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        // The W36 slice exercises the STOCK source-resolution path, so the
        // driver runs from a copy with no plugin dylib beside it — the
        // auto-located `-Zcodegen-backend` attempt (the §2.4.1 FE node) is
        // W37+/D-04 growth territory and, measured, refuses real-world
        // crates this slice resolves: a rustc-side ABI diagnostic (SIMD
        // register-passing instances, e.g. `find-msvc-tools`'s core::simd
        // reach at opt-level 0) ends the attempt without a plugin-recorded
        // reason, and INV-01's worker-side check refuses an unrecorded
        // fallback honestly. The stock sessions build the closure.
        driver: Some(stock_driver_copy(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// Copy the cargo-built driver binary beside `dir` (no plugin dylib
/// there) and return its path — the harness's stock-path driver.
fn stock_driver_copy(dir: &Path) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-stock-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

/// The acceptance: the member's registry closure (`cc` → `shlex`, `libc`)
/// resolves from the local cargo registry cache and builds cold through
/// real workers — the external lib units compile to rlibs the member's
/// `--extern` table binds, exactly what a workspace lib dependency is.
#[test]
fn a_workspace_with_registry_lib_dependencies_builds_cold_through_real_workers() {
    let dir = scratch("cold");
    write_fixture(&dir);

    let report = run_build(&request(&dir)).expect("the registry closure builds cold");
    let names: Vec<&str> = report.units.iter().map(|unit| unit.name.as_str()).collect();
    assert!(
        names.contains(&"reglib") && names.contains(&"cc") && names.contains(&"libc"),
        "the member and its registry closure are scheduled: {names:?}"
    );
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "a fresh build rebuilds every unit, external ones included"
    );
    for name in ["reglib", "cc", "shlex", "libc"] {
        let unit = report
            .units
            .iter()
            .find(|unit| unit.name == name)
            .unwrap_or_else(|| panic!("{name} is scheduled"));
        assert!(unit.rlib.is_file(), "{name}'s rlib landed");
    }

    fs::remove_dir_all(&dir).unwrap();
}

/// The warm path and INV-04's unit granularity: the second build no-ops;
/// editing the MEMBER rebuilds exactly the member — the external crates'
/// records are content-keyed on their cache trees and never move.
#[test]
fn the_warm_build_noops_and_editing_the_member_rebuilds_exactly_it() {
    let dir = scratch("warm");
    write_fixture(&dir);

    let _ = run_build(&request(&dir)).expect("the cold build succeeds");
    let second = run_build(&request(&dir)).expect("the warm build succeeds");
    assert!(second.already_built, "the warm build is a no-op");
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilds on the warm path"
    );

    let lib = dir.join("reglib/src/lib.rs");
    let mut source = fs::read_to_string(&lib).unwrap();
    source.push_str("\npub fn edited_marker() -> i32 {\n    7\n}\n");
    fs::write(&lib, source).unwrap();
    let third = run_build(&request(&dir)).expect("the rebuild succeeds");
    let rebuilt: Vec<&str> = third
        .units
        .iter()
        .filter(|unit| unit.rebuilt)
        .map(|unit| unit.name.as_str())
        .collect();
    assert_eq!(
        rebuilt,
        vec!["reglib"],
        "the member edit rebuilds exactly the member (INV-04): {rebuilt:?}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The planted control (§3.7): the lock pins `libc 0.2.999` — a version
/// the cache does not carry while it carries the neighbor `0.2.191`. The
/// resolver must refuse with the pin named and never serve the
/// neighboring tree: compiling against the neighbor's bytes would be
/// INV-01's missing-input bug, dressed as a resolution.
#[test]
fn a_cache_miss_refuses_and_a_neighboring_version_is_never_served() {
    let dir = scratch("near-miss");
    write_fixture(&dir);
    repin_libc(&dir, "0.2.999");

    let error = run_build(&request(&dir)).expect_err("a cache miss refuses the build");
    let message = error.to_string();
    assert!(
        matches!(error, DriverError::Ingest(_)),
        "the refusal is the §2.1 ingest class: {message}"
    );
    assert!(
        message.contains("libc") && message.contains("0.2.999"),
        "the refusal names the package and the pinned version: {message}"
    );
    assert!(
        message.contains("0.2.191"),
        "the refusal names the version the cache actually carries: {message}"
    );

    fs::remove_dir_all(&dir).unwrap();
}
