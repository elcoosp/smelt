//! W41 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — the multi-version
//! registry closure through the REAL driver seam, quoted from the plan
//! order:
//!
//! > "**W41 · Multi-version registry closure · L · smelt-driver:** lift the
//! >  one-name-per-build refusal — semver-incompatible duplicates resolve
//! >  with -C metadata disambiguation (the W33 build-dep precedent).
//! >  Acceptance: a fixture pinning two versions of one crate builds; the
//! >  neighbor-version planted control still refuses a wrong-version serve."
//!
//! The real seam is the one W36–W40 landed: the graph's edges bind a
//! dependency by its resolved (package, version) — never the first unit
//! answering to the name — each member's declared `path` names the tree
//! its resolved version builds from, and a crate-name-collided lib unit's
//! artifacts disambiguate with a stable per-unit `-C metadata` /
//! `-C extra-filename` suffix, so both versions compile, write distinct
//! files, and every consumer binds its own version through an exact
//! `--extern` path. The compile-or-fail fns prove the binding: each
//! consumer calls a function only its version exposes.
//!
//! The neighbor-version planted control: a lock row repinned to a version
//! the closure does not carry refuses the build, naming the miss — the
//! wrong-version serve cargo's lock forbids, never guessed.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_cas::Profile;
use smelt_driver::{BuildRequest, run_build};

/// The fixture: two members, each pinning its own version of `dup` through
/// a declared `path` + exact version. The two trees expose DIFFERENT
/// functions, so a consumer compiled against the wrong version's rlib
/// fails to resolve its call — the compile-or-fail proof that the
/// `-C metadata` disambiguation bound each consumer to its own closure
/// node.
const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"app\", \"other\"]\nexclude = [\"dup-v1\", \"dup-v2\"]\nresolver = \"2\"\n";

const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ndup = { path = \"../dup-v1\", version = \"1.0.0\" }\n";

const APP_LIB: &str = "\
pub fn call() -> &'static str {
    dup::only_in_one()
}
";

const OTHER_MANIFEST: &str = "\
[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ndup = { path = \"../dup-v2\", version = \"2.0.0\" }\n";

const OTHER_LIB: &str = "\
pub fn call() -> &'static str {
    dup::only_in_two()
}
";

const DUP_ONE_MANIFEST: &str = "\
[package]\nname = \"dup\"\nversion = \"1.0.0\"\nedition = \"2021\"\n";

const DUP_ONE_LIB: &str = "pub fn only_in_one() -> &'static str {\n    \"one\"\n}\n";

const DUP_TWO_MANIFEST: &str = "\
[package]\nname = \"dup\"\nversion = \"2.0.0\"\nedition = \"2021\"\n";

const DUP_TWO_LIB: &str = "pub fn only_in_two() -> &'static str {\n    \"two\"\n}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-m9-multiversion-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the fixture into `dir` and resolve its lockfile offline (the
/// members and the two `dup` trees are path-only; the lock never reaches
/// the network).
fn write_fixture(dir: &Path) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    for (name, manifest, lib) in [
        ("app", APP_MANIFEST, APP_LIB),
        ("other", OTHER_MANIFEST, OTHER_LIB),
        ("dup-v1", DUP_ONE_MANIFEST, DUP_ONE_LIB),
        ("dup-v2", DUP_TWO_MANIFEST, DUP_TWO_LIB),
    ] {
        let pkg = dir.join(name);
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(pkg.join("Cargo.toml"), manifest).unwrap();
        fs::write(pkg.join("src/lib.rs"), lib).unwrap();
    }
    let status =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .status()
            .expect("cargo resolves the fixture lockfile");
    assert!(status.success(), "the fixture lockfile resolves offline");
}

/// Copy the cargo-built driver binary beside `dir` (no plugin dylib
/// there) and return its path — the harness's deterministic driver.
fn stock_driver_copy(dir: &Path) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-multiversion-stock-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(stock_driver_copy(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: Profile::Dev,
        stock_demand: false,
    }
}

fn rebuilt(report: &smelt_driver::BuildReport, name: &str) -> bool {
    report
        .units
        .iter()
        .find(|unit| unit.name == name)
        .unwrap_or_else(|| panic!("the unit {name} is scheduled"))
        .rebuilt
}

/// The acceptance: the fixture pinning two versions of one crate builds
/// cold through real workers — both versions' rlibs land under distinct
/// suffixed names, and the warm build that follows no-ops.
#[test]
fn a_fixture_pinning_two_versions_of_one_crate_builds_and_noops_warm() {
    let dir = scratch("build");
    write_fixture(&dir);

    let first = run_build(&request(&dir)).expect("the two-version closure builds");
    assert!(
        first.units.iter().all(|unit| unit.rebuilt),
        "a fresh build rebuilds every unit"
    );
    // Four units: app, other, and the two dup versions.
    assert_eq!(first.units.len(), 4, "every member + both dup versions");
    for name in ["app", "other"] {
        let unit = first
            .units
            .iter()
            .find(|unit| unit.name == name)
            .expect("the consumer is scheduled");
        assert!(unit.rlib.is_file(), "{name}'s rlib landed");
    }
    // The two dup rlibs landed under DISTINCT names — the per-unit
    // disambiguation suffix. The unsuffixed `libdup.rlib` does not exist:
    // the collision always suffixes.
    let rlibs: Vec<String> = fs::read_dir(dir.join("target/smelt/out"))
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            (name.starts_with("libdup")
                && std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("rlib")))
            .then_some(name)
        })
        .collect();
    assert_eq!(
        rlibs.len(),
        2,
        "both dup versions' rlibs landed, distinct: {rlibs:?}"
    );
    assert!(
        rlibs.iter().all(|name| name != "libdup.rlib"),
        "the collided artifacts are suffixed, never one shared name: {rlibs:?}"
    );

    let second = run_build(&request(&dir)).expect("the second build succeeds");
    assert!(second.already_built, "the warm build is a no-op");
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilt on the warm path"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// Editing one version's source rebuilds exactly its reach: the edited
/// version's unit and ITS consumer move; the other version and its
/// consumer stay warm — the (package, version) edge binding keeps the
/// two closures apart.
#[test]
fn editing_one_version_rebuilds_exactly_its_own_reach() {
    let dir = scratch("edit");
    write_fixture(&dir);
    let _ = run_build(&request(&dir)).expect("the first build succeeds");

    let leaf = dir.join("dup-v1/src/lib.rs");
    let mut source = fs::read_to_string(&leaf).unwrap();
    source.push_str("pub const ONE_TOUCHED: u32 = 1;\n");
    fs::write(&leaf, source).unwrap();

    let report = run_build(&request(&dir)).expect("the rebuild succeeds");
    assert!(
        rebuilt(&report, "dup"),
        "the edited version's unit rebuilds"
    );
    assert!(rebuilt(&report, "app"), "its consumer follows");
    assert!(
        !rebuilt(&report, "other"),
        "the other version's consumer stays warm"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The neighbor-version planted control: a lock row repinned to a version
/// the closure does not carry refuses the build, naming the miss — the
/// wrong-version serve cargo's lock forbids is never guessed.
#[test]
fn a_neighbor_version_pin_refuses_naming_the_miss() {
    let dir = scratch("planted");
    write_fixture(&dir);
    let _ = run_build(&request(&dir)).expect("the first build succeeds");

    // Plant: the lock's dup 1.0.0 row moves to 0.9.9 — a version no tree
    // carries. The build must refuse, not compile a neighbor.
    let lock_path = dir.join("Cargo.lock");
    let lock = fs::read_to_string(&lock_path).unwrap();
    let mut out = String::new();
    let mut in_dup_row = false;
    let mut repinned = false;
    for line in lock.lines() {
        if line == "[[package]]" {
            in_dup_row = false;
        }
        if line.trim() == "name = \"dup\"" {
            in_dup_row = true;
        }
        if in_dup_row && line.trim_start().starts_with("version =") && !repinned {
            out.push_str("version = \"0.9.9\"\n");
            repinned = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    assert!(repinned, "the lock carries the dup row to repin");
    fs::write(&lock_path, out).unwrap();

    let error =
        run_build(&request(&dir)).expect_err("the neighbor-version lock refuses, it never serves");
    let message = error.to_string();
    assert!(
        message.contains("dup"),
        "the refusal names the package: {message}"
    );
    assert!(
        message.contains("0.9.9") || message.contains("1.0.0"),
        "the refusal names the versions: {message}"
    );

    fs::remove_dir_all(&dir).unwrap();
}
