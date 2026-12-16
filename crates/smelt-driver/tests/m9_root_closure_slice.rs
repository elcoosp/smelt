//! W49 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — the CORPUS-RG
//! end-to-end BUILD's slice semantics, quoted from the plan row:
//!
//! > "with W40/W41/W42/W47/W48 landed, the rg closure should BUILD
//! >  end-to-end. Run `xtask corpus rg` + `bounds --rg-dir` and record the
//! >  ruling as resolved (or name the next precise boundary)."
//!
//! The launch corpus is ripgrep at a pinned revision — a real workspace
//! whose ROOT manifest carries the root package (`ripgrep`, the `rg` bin)
//! beside the `[workspace]` table. Cargo's own build edge builds the ROOT
//! PACKAGE'S CLOSURE: the members the root package reaches (its path deps
//! plus everything their lock rows resolve), never a member nobody
//! depends on — `crates/pcre2` sits in the members list, its `pcre2`
//! feature is off, and `cargo build` never schedules the feature-gated
//! `pcre2-sys` chain. The driver's slice is the same shape or the
//! launch-gate build is not cargo's: the slice roots on the root
//! package's units when the root manifest carries a root `[package]`,
//! and keeps the every-member slice for the workspace-only manifests the
//! generated corpora (and every earlier fixture) use.
//!
//! The planted boundary this pins: without the root-package slice the
//! driver schedules every member — on CORPUS-RG that drags the
//! feature-gated `grep-pcre2` arm into the build, whose `pcre2-sys`
//! registry chain needs build-script `OUT_DIR` artifacts no fixture-shaped
//! build-script pass generates — a refusal the plan forbids faking away.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_driver::{BuildRequest, run_build};

/// The root-package fixture: the root manifest carries the root package
/// `app` (bin-only, the `rg` shape) beside the `[workspace]` table; the
/// members are `helper` (a lib the bin depends on) and `orphan` (a lib
/// nothing depends on — cargo's own build edge never schedules it).
const ROOT_PACKAGE_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
\n\
[dependencies]\n\
helper = { path = \"helper\" }\n\
\n\
[workspace]\nmembers = [\"helper\", \"orphan\"]\nresolver = \"2\"\n";

/// The workspace-only twin: the same members, no root package — the
/// generated-corpora shape whose slice stays every member.
const WORKSPACE_ONLY_MANIFEST: &str = "\
[workspace]\nmembers = [\"helper\", \"orphan\"]\nresolver = \"2\"\n";

const APP_MAIN: &str = "\
fn main() {\n\
    println!(\"{}\", helper::stamp());\n\
}\n";

const HELPER_MANIFEST: &str = "\
[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const HELPER_LIB: &str = "\
pub fn stamp() -> u64 {\n\
    7\n\
}\n";

const ORPHAN_MANIFEST: &str = "\
[package]\nname = \"orphan\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const ORPHAN_LIB: &str = "\
pub fn echo() -> u64 {\n\
    11\n\
}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-root-slice-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Lay out the fixture: the root manifest (the caller's shape), the root
/// package's bin source, the two member trees, and the lock the offline
/// resolver pins.
fn write_fixture(dir: &Path, root_manifest: &str) {
    fs::write(dir.join("Cargo.toml"), root_manifest).unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), APP_MAIN).unwrap();
    for (name, manifest, body) in [
        ("helper", HELPER_MANIFEST, HELPER_LIB),
        ("orphan", ORPHAN_MANIFEST, ORPHAN_LIB),
    ] {
        let pkg = dir.join(name);
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(pkg.join("Cargo.toml"), manifest).unwrap();
        fs::write(pkg.join("src/lib.rs"), body).unwrap();
    }
    let generated =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .status()
            .expect("cargo resolves the fixture lockfile");
    assert!(generated.success(), "the fixture lockfile resolves offline");
}

/// The stock-path request: the driver copy beside `dir` carries no plugin
/// dylib, so the closure compiles through the stock sessions (the
/// `m8_registry_closure` convention).
fn request(dir: &Path) -> BuildRequest {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-stock-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    fs::copy(&exe, &copy).expect("the driver binary copies");
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(copy),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// W49 NOUN A's slice semantics: the root package's closure IS the build.
/// The `app` bin unit joins the slice (the checkout-local bin the W37
/// stock path compiles), `helper` rides the dependency edge, and `orphan`
/// — the member nothing depends on — stays out, exactly as cargo's own
/// build edge leaves it.
#[test]
fn the_root_package_closure_is_the_slice() {
    let dir = scratch("root-closure");
    write_fixture(&dir, ROOT_PACKAGE_MANIFEST);
    let report = run_build(&request(&dir)).expect("the root-closure build runs");
    let names: Vec<&str> = report.units.iter().map(|unit| unit.name.as_str()).collect();
    assert!(
        names.contains(&"app"),
        "the root package's bin unit builds: {names:?}"
    );
    let bin = report
        .units
        .iter()
        .find(|unit| unit.name == "app")
        .expect("the app bin unit is in the report");
    assert!(
        matches!(bin.kind, smelt_cas::TargetKind::Bin),
        "the root package's unit is the bin: {:?}",
        bin.kind
    );
    assert!(
        bin.rebuilt,
        "the cold build rebuilt the bin, not reused: {names:?}"
    );
    assert!(
        !names.contains(&"orphan"),
        "the member nothing depends on stays out of the root closure: {names:?}"
    );
    assert!(
        names.contains(&"helper"),
        "the bin's path dep builds: {names:?}"
    );
}

/// The generated-corpora twin: a workspace-only root manifest keeps the
/// every-member slice — both members build (the W02/W31 corpus shape the
/// whole suite's legs stand on), the regression guard for the root-package
/// slicing.
#[test]
fn a_workspace_only_root_keeps_the_every_member_slice() {
    let dir = scratch("workspace-only");
    write_fixture(&dir, WORKSPACE_ONLY_MANIFEST);
    let report = run_build(&request(&dir)).expect("the workspace-only build runs");
    let names: Vec<&str> = report.units.iter().map(|unit| unit.name.as_str()).collect();
    assert!(
        names.contains(&"helper") && names.contains(&"orphan"),
        "both members build when the root carries no package: {names:?}"
    );
}
