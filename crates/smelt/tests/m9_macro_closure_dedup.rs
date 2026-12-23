//! M1 acceptance — the per-macro closure dedup, the plan's second-named
//! residual, quoted from `docs/STATUS.md` (the W50-completion row's queue,
//! carried from the W47/W48 rows' named-residual lists and
//! `docs/ARCHITECTURE.md` §5):
//!
//! > "the named residuals (the checkout-local macro-dep boundary, the
//! >  per-macro closure dedup, the pre-pass multi-version disambiguation)
//! >  and the REF-MAC lanes are the next session's eligible work."
//!
//! > "the per-macro closure is not deduplicated across TWO macro crates
//! >  (two macros sharing syn each compile their own)" — W48's named
//! >   residual, still open in `crates/smelt-driver/src/proc_macro.rs`'s
//! >   module doc.
//!
//! The engine defect the acceptance pins: one pre-pass compiles each
//! macro's own dep closure ([`proc_macro.rs::compile_dep_closure`]), and
//! the members' reuse ledger rides the records store — whose staged
//! records are invisible to `get` until the pre-pass commits (the W43
//! delta-chain contract). So within ONE build the second macro sharing a
//! member never sees the first macro's just-stored prior and re-spawns the
//! same worker job: two macros sharing `dep-one` compile it twice. The fix
//! is the in-build closure ledger: one memo per pre-pass keyed (package,
//! version); a member compiles at most once per build and every later
//! macro's plan serves from the memo.
//!
//! The real seam is the `smelt` binary and the driver's real worker spawns:
//! the fixture carries TWO checkout-local `[lib] proc-macro = true` members
//! whose manifests both declare the REGISTRY-sourced `dep-one`, and the
//! consumer invokes BOTH macros in const contexts whose values pin the
//! linked closure (dep 7 + each manifest's own line count). Planted
//! control: the dep edit's reach — the shared member's edit re-compiles the
//! member once and reaches BOTH macros and the consumer (the ledger's dep
//! identity moved for every macro that folded it).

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

use smelt::json::JsonValue;
use smelt_cas::{FileStore, Store};
use smelt_driver::{
    BuildRequest, ClosureMemberRun, MacroDepPrior, ProcMacroOutcome, ProcMacroPrior,
    macro_dep_prior_key, proc_macro_prior_key, run_build,
};

/// The shared dep's manifest: a plain registry lib (the closure's leaf —
/// the `quote`-beside-two-macros shape a real workspace carries).
const DEP_ONE_MANIFEST: &str =
    "[package]\nname = \"dep-one\"\nversion = \"1.0.0\"\nedition = \"2018\"\n";

/// The shared dep's source: the constant both macros' expansions fold —
/// the value proof rides it (a dylib linked against a different closure
/// computes a different value).
const DEP_ONE_LIB: &str = "pub const STAMP: u32 = 7;\n";

/// The first macro's manifest: ten lines, so its expansion folds
/// `7 + 10 = 17`.
const MACRO_ONE_MANIFEST: &str = "\
[package]\n\
name = \"macro-one\"\n\
version = \"0.1.0\"\n\
edition = \"2018\"\n\
\n\
[lib]\n\
proc-macro = true\n\
\n\
[dependencies]\n\
dep-one = \"1.0\"\n";

/// The second macro's manifest: twelve lines (two comment lines longer), so
/// its expansion folds `7 + 12 = 19` — a distinct value the two proof
/// constants pin independently.
const MACRO_TWO_MANIFEST: &str = "\
# the second macro's own surface\n\
# (two lines longer than macro-one's)\n\
[package]\n\
name = \"macro-two\"\n\
version = \"0.1.0\"\n\
edition = \"2018\"\n\
\n\
[lib]\n\
proc-macro = true\n\
\n\
[dependencies]\n\
dep-one = \"1.0\"\n";

/// The macro crate's source (the same body both members carry, each
/// `include_str!`ing its OWN manifest): the expansion evaluates
/// `dep_one::STAMP` at expansion time, so the host dylib must have LINKED
/// the dep rlib the pre-pass compiled and joined — a build that skipped the
/// closure cannot expand, and the expansion's value proves WHICH closure
/// the dylib carried.
const MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
const MANIFEST: &str = include_str!(\"../Cargo.toml\");\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    let stamp = dep_one::STAMP;\n\
    let lines = MANIFEST.lines().count() as u32;\n\
    format!(\"{}u32\", stamp + lines).parse().unwrap()\n\
}\n";

/// The consumer's manifest: it depends on BOTH macros the way a real
/// workspace consumer does.
const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
\n\
[dependencies]\nmacro-one = { path = \"../macro-one\" }\nmacro-two = { path = \"../macro-two\" }\n";

/// The consumer's source: both macros invoked in const contexts, each proof
/// pinning its own macro's closure (17 = dep 7 + macro-one's 10 manifest
/// lines; 19 = dep 7 + macro-two's 12). A build that served either macro a
/// wrong or missing closure fails this compile, never silently.
const APP_LIB: &str = "\
pub const ONE: u32 = macro_one::value_of!();\n\
pub const TWO: u32 = macro_two::value_of!();\n\
\n\
const _ONE_PROOF: [(); 17] = [(); ONE as usize];\n\
const _TWO_PROOF: [(); 19] = [(); TWO as usize];\n";

/// The consumer's source after the dep edit: the cache tree's STAMP moves
/// 7 → 11, so both proofs move (17 → 21, 19 → 23) — the edit's reach runs
/// through the SHARED member into both expansions.
const APP_LIB_EDITED: &str = "\
pub const ONE: u32 = macro_one::value_of!();\n\
pub const TWO: u32 = macro_two::value_of!();\n\
\n\
const _ONE_PROOF: [(); 21] = [(); ONE as usize];\n\
const _TWO_PROOF: [(); 23] = [(); TWO as usize];\n";

/// The hand-written lock: `app` → both checkout-local macros (no source
/// row) → `dep-one` (one registry row both macros' closures resolve).
fn lock() -> String {
    String::from(
        "# This file is automatically @generated by Cargo.\n\
         # It is not intended for manual editing.\n\
         version = 4\n\n\
         [[package]]\n\
         name = \"app\"\n\
         version = \"0.1.0\"\n\
         dependencies = [\n\
         \"macro-one\",\n\
         \"macro-two\",\n\
         ]\n\n\
         [[package]]\n\
         name = \"macro-one\"\n\
         version = \"0.1.0\"\n\
         dependencies = [\n\
         \"dep-one\",\n\
         ]\n\n\
         [[package]]\n\
         name = \"macro-two\"\n\
         version = \"0.1.0\"\n\
         dependencies = [\n\
         \"dep-one\",\n\
         ]\n\n\
         [[package]]\n\
         name = \"dep-one\"\n\
         version = \"1.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9macdedup-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the fixture checkout: the workspace root with all three members in
/// the checkout (the macros are members, never cache trees), the
/// hand-written lock, and the fixture `CARGO_HOME` carrying the dep's
/// pinned cache tree. Returns the cache path.
fn write_checkout(dir: &Path) -> PathBuf {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"macro-one\", \"macro-two\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, manifest) in [
        ("macro-one", MACRO_ONE_MANIFEST),
        ("macro-two", MACRO_TWO_MANIFEST),
    ] {
        let mac = dir.join(name);
        fs::create_dir_all(mac.join("src")).unwrap();
        fs::write(mac.join("Cargo.toml"), manifest).unwrap();
        fs::write(mac.join("src/lib.rs"), MACRO_LIB).unwrap();
    }
    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), APP_MANIFEST).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    fs::write(dir.join("Cargo.lock"), lock()).unwrap();
    let cache_home = dir.join("cargo-home");
    let index = cache_home.join("registry/src/index.crates.io-1949cf8c6b5b557f");
    let dep_tree = index.join("dep-one-1.0.0");
    fs::create_dir_all(dep_tree.join("src")).unwrap();
    fs::write(dep_tree.join("Cargo.toml"), DEP_ONE_MANIFEST).unwrap();
    fs::write(dep_tree.join("src/lib.rs"), DEP_ONE_LIB).unwrap();
    cache_home
}

/// The host dylib one macro compiles to (the version-suffixed name the W42
/// precedent keeps, dashes normalized the way `host_dylib_path` spells it —
/// two macros carry two dylibs, never one shared file).
fn host_dylib(dir: &Path, macro_name: &str) -> PathBuf {
    dir.join("target/smelt/proc-macro-host").join(format!(
        "lib{}-0.1.0{}",
        macro_name.replace('-', "_"),
        std::env::consts::DLL_SUFFIX
    ))
}

/// The dep rlib the pre-pass compiled for the shared closure member: the
/// version-suffixed name, under the pre-pass's own deps directory. ONE file
/// — the dedup's whole point.
fn dep_rlib(dir: &Path) -> PathBuf {
    dir.join("target/smelt/proc-macro-host/deps")
        .join("libdep_one-1.0.0.rlib")
}

/// The in-process request the ledger legs drive: the driver binary pinned
/// beside the `smelt` binary, two workers, the stock dev profile, no plugin
/// (the pre-pass is stock-path by construction, §3.1).
fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(
            PathBuf::from(env!("CARGO_BIN_EXE_smelt"))
                .parent()
                .map(|parent| parent.join("smelt-driver"))
                .expect("the smelt binary names its target dir"),
        ),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// Pin `CARGO_HOME` for one in-process `run_build` call (the
/// `m9_checkout_macro_deps` precedent) — the resolution reads the env var,
/// never a parameter.
fn with_cache<F, T>(cache: &Path, body: F) -> T
where
    F: FnOnce() -> T,
{
    // The env var is process-global while the binary's tests run in
    // parallel: serialize every pinned-cache leg so one test can never
    // observe another's CARGO_HOME.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = std::env::var_os("CARGO_HOME");
    // Safety: the lock makes this leg the only env writer, and the wrapper
    // restores the previous value before releasing it.
    unsafe { std::env::set_var("CARGO_HOME", cache) };
    let outcome = body();
    match previous {
        Some(value) => unsafe { std::env::set_var("CARGO_HOME", value) },
        None => unsafe { std::env::remove_var("CARGO_HOME") },
    }
    outcome
}

/// The proc-macro prior ledger one checkout's records store holds.
fn macro_prior_of(dir: &Path, package: &str) -> ProcMacroPrior {
    let records =
        FileStore::open(&dir.join("target/smelt/records.cas")).expect("the records store opens");
    let key = proc_macro_prior_key(package, "0.1.0");
    let (tag, bytes) = records
        .get(&key)
        .expect("the records store reads")
        .expect("the build stored the proc-macro prior");
    let (kind, _) = smelt_cas::Tag::unpack(tag).expect("the tag unpacks");
    assert_eq!(kind, smelt_cas::Tag::Manifest, "the prior is a manifest");
    ProcMacroPrior::decode(&bytes).expect("the prior decodes")
}

/// The dep-closure prior ledger one checkout's records store holds.
fn dep_prior_of(dir: &Path) -> MacroDepPrior {
    let records =
        FileStore::open(&dir.join("target/smelt/records.cas")).expect("the records store opens");
    let key = macro_dep_prior_key("dep-one", "1.0.0");
    let (_, bytes) = records
        .get(&key)
        .expect("the records store reads")
        .expect("the build stored the dep-closure prior");
    MacroDepPrior::decode(&bytes).expect("the dep prior decodes")
}

/// One macro's run row from the report, keyed by package (the report's
/// proc-macro rows are the pre-pass's per-crate answers).
fn macro_row<'a>(report: &'a smelt_driver::BuildReport, package: &str) -> &'a ProcMacroOutcome {
    report
        .proc_macros
        .iter()
        .find(|row| row.package == package)
        .unwrap_or_else(|| panic!("the report carries the {package} row"))
}

/// The shared member's run row in one macro's closure evidence.
fn member_row<'a>(row: &'a ProcMacroOutcome, package: &str, version: &str) -> &'a ClosureMemberRun {
    row.closure
        .iter()
        .find(|member| member.package == package && member.version == version)
        .unwrap_or_else(|| {
            panic!(
                "the {} row carries the {package} {version} member",
                row.package
            )
        })
}

fn units_of(report: &JsonValue) -> Vec<&JsonValue> {
    report
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units")
        .iter()
        .collect()
}

/// The unit named `name` rebuilt on this build.
fn rebuilt(report: &JsonValue, name: &str) -> bool {
    units_of(report)
        .iter()
        .copied()
        .find(|unit| unit.get("name").and_then(JsonValue::as_str) == Some(name))
        .expect("the unit is in the report")
        .get("rebuilt")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
}

/// Drive the REAL binary: `smelt build --no-plugin --json` as a spawned
/// child at `dir`, `CARGO_HOME` pinned to the fixture cache.
fn build_json(dir: &Path, cache_home: &Path) -> JsonValue {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt"));
    let output = Command::new(&exe)
        .args(["build", "--no-plugin", "--json"])
        .current_dir(dir)
        .env("CARGO_HOME", cache_home)
        .output()
        .expect("the smelt binary spawns");
    assert!(
        output.status.success(),
        "the build succeeded\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    JsonValue::parse(stdout.trim()).expect("the build prints one JSON object")
}

/// The acceptance's core leg: TWO macros sharing one registry dep compile
/// that dep's rlib EXACTLY ONCE on a cold build — the first macro's closure
/// row reports the real worker compile (`ran`), the second macro's row
/// reports the in-build ledger serve (`hit`, no second spawn), and the
/// pre-pass's deps directory carries ONE rlib file. The consumer's two
/// value proofs pin that each dylib LINKED the shared member.
#[test]
fn two_macros_sharing_a_dep_compile_its_rlib_once_cold() {
    let dir = scratch("cold");
    let cache = write_checkout(&dir);

    let report = with_cache(&cache, || {
        run_build(&request(&dir)).expect("the cold build")
    });
    assert!(
        !report.already_built,
        "a fresh fixture builds, never answers already-built"
    );
    assert_eq!(report.proc_macros.len(), 2, "one row per macro crate");

    // The first macro's plan hit the ledger cold: the shared member
    // compiled through a real worker (`ran`), never served.
    let one = macro_row(&report, "macro-one");
    let one_member = member_row(one, "dep-one", "1.0.0");
    assert!(
        one_member.ran && !one_member.hit,
        "the first macro's closure compiled the shared member: {one_member:?}"
    );
    // The second macro's plan serves the SAME member from the in-build
    // ledger: no second worker job, the serve reported honestly.
    let two = macro_row(&report, "macro-two");
    let two_member = member_row(two, "dep-one", "1.0.0");
    assert!(
        !two_member.ran && two_member.hit,
        "the second macro's closure served the shared member from the ledger: {two_member:?}"
    );
    // The whole pre-pass compiled the member exactly once.
    let compiles: usize = report
        .proc_macros
        .iter()
        .flat_map(|row| row.closure.iter())
        .filter(|member| member.package == "dep-one")
        .filter(|member| member.ran)
        .count();
    assert_eq!(
        compiles, 1,
        "the shared member compiled exactly once across both closures"
    );

    // One rlib file on disk — the duplicate compile would have written the
    // same path twice; the ledger never spawns the second job.
    assert!(
        dep_rlib(&dir).is_file(),
        "the shared member's rlib landed under the pre-pass deps dir"
    );
    assert!(
        host_dylib(&dir, "macro-one").is_file() && host_dylib(&dir, "macro-two").is_file(),
        "both macros compiled to their own host dylibs"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The warm half: the second build serves BOTH closures from the ledger
/// (stored prior restore + in-build memo), nothing rebuilds, and both
/// dylibs serve byte-identical from the CAS.
#[test]
fn the_warm_build_serves_both_closures_from_the_ledger() {
    let dir = scratch("warm");
    let cache = write_checkout(&dir);

    with_cache(&cache, || {
        run_build(&request(&dir)).expect("the cold build")
    });
    let cold_one = fs::read(host_dylib(&dir, "macro-one")).expect("the cold dylib reads");
    let cold_two = fs::read(host_dylib(&dir, "macro-two")).expect("the cold dylib reads");
    let cold_rlib = fs::read(dep_rlib(&dir)).expect("the cold rlib reads");

    let report = with_cache(&cache, || {
        run_build(&request(&dir)).expect("the warm build")
    });
    assert!(
        report.units.iter().all(|unit| !unit.rebuilt),
        "the warm build rebuilt nothing"
    );
    for package in ["macro-one", "macro-two"] {
        let row = macro_row(&report, package);
        assert!(
            !row.ran && row.hit,
            "{package}'s dylib served from the CAS on the warm build"
        );
        let member = member_row(row, "dep-one", "1.0.0");
        assert!(
            !member.ran && member.hit,
            "{package}'s closure served the shared member from the ledger: {member:?}"
        );
    }
    assert_eq!(
        cold_one,
        fs::read(host_dylib(&dir, "macro-one")).expect("the warm dylib reads"),
        "macro-one's dylib served byte-identical"
    );
    assert_eq!(
        cold_two,
        fs::read(host_dylib(&dir, "macro-two")).expect("the warm dylib reads"),
        "macro-two's dylib served byte-identical"
    );
    assert_eq!(
        cold_rlib,
        fs::read(dep_rlib(&dir)).expect("the warm rlib reads"),
        "the shared member's rlib served byte-identical"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The ledger's consistency: the shared member's stored prior carries ONE
/// rlib key, and BOTH macros' priors fold exactly that key (the §3.1
/// "every read ... becomes part of the result's key" fold — each macro's
/// expansion key tracks the same compiled member).
#[test]
fn both_macros_priors_fold_the_same_shared_member_key() {
    let dir = scratch("fold");
    let cache = write_checkout(&dir);

    with_cache(&cache, || {
        run_build(&request(&dir)).expect("the cold build")
    });
    let dep_prior = dep_prior_of(&dir);
    let one_prior = macro_prior_of(&dir, "macro-one");
    let two_prior = macro_prior_of(&dir, "macro-two");
    assert_eq!(
        one_prior.deps,
        vec![dep_prior.rlib],
        "macro-one's prior folds the shared member's rlib key"
    );
    assert_eq!(
        two_prior.deps,
        vec![dep_prior.rlib],
        "macro-two's prior folds the SAME rlib key — one compiled member"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// Planted control: the shared member's EDIT re-compiles the member once
/// and its reach runs through EVERY macro that folded it — both dylibs
/// move, the consumer rebuilds, and both value proofs pin the new stamp.
/// A ledger that served a stale member (or forgot the reach) fails here.
#[test]
fn the_shared_member_edit_reaches_both_macros_and_the_consumer() {
    let dir = scratch("edit");
    let cache = write_checkout(&dir);

    with_cache(&cache, || {
        run_build(&request(&dir)).expect("the cold build")
    });
    let cold_one = fs::read(host_dylib(&dir, "macro-one")).expect("the cold dylib reads");
    let cold_two = fs::read(host_dylib(&dir, "macro-two")).expect("the cold dylib reads");
    let cold_prior = dep_prior_of(&dir);

    // The dep edit: the cache tree's source moves (STAMP 7 → 11). Both
    // consumer proofs move with it (17 → 21, 19 → 23).
    let dep_lib = cache
        .join("registry/src/index.crates.io-1949cf8c6b5b557f")
        .join("dep-one-1.0.0/src/lib.rs");
    fs::write(&dep_lib, "pub const STAMP: u32 = 11;\n").unwrap();
    fs::write(dir.join("app/src/lib.rs"), APP_LIB_EDITED).unwrap();

    let report = with_cache(&cache, || {
        run_build(&request(&dir)).expect("the edited build")
    });
    let warm_prior = dep_prior_of(&dir);
    assert_ne!(
        cold_prior.source, warm_prior.source,
        "the dep edit moved the member's input identity"
    );
    // The edited member compiled once (the reach's only fresh job) and
    // BOTH macros served it from the ledger.
    let compiles: usize = report
        .proc_macros
        .iter()
        .flat_map(|row| row.closure.iter())
        .filter(|member| member.package == "dep-one")
        .filter(|member| member.ran)
        .count();
    assert_eq!(compiles, 1, "the edited member compiled exactly once");
    for package in ["macro-one", "macro-two"] {
        let row = macro_row(&report, package);
        assert!(
            row.ran,
            "{package}'s dylib recompiled: its prior's dep identity moved"
        );
    }
    assert_ne!(
        cold_one,
        fs::read(host_dylib(&dir, "macro-one")).expect("the warm dylib reads"),
        "the edit reached macro-one's dylib"
    );
    assert_ne!(
        cold_two,
        fs::read(host_dylib(&dir, "macro-two")).expect("the warm dylib reads"),
        "the edit reached macro-two's dylib"
    );
    assert!(
        report
            .units
            .iter()
            .any(|unit| unit.package == "app" && unit.rebuilt),
        "the dep edit reached the consumer"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The real-binary leg: the same fixture through the spawned `smelt build`
/// child (INV-07 — the CLI is the noun's external interface), where the
/// shared member never appears as a scheduled unit (the macro-only closure
/// stays pre-pass-owned) and the warm build is a no-op.
#[test]
fn the_real_binary_builds_the_two_macro_fixture_and_never_schedules_the_shared_member() {
    let dir = scratch("binary");
    let cache = write_checkout(&dir);

    let cold = build_json(&dir, &cache);
    assert!(rebuilt(&cold, "app"), "a fresh build rebuilds the consumer");
    for phantom in ["macro-one", "macro-two", "dep-one"] {
        assert!(
            units_of(&cold)
                .into_iter()
                .all(|unit| unit.get("package").and_then(JsonValue::as_str) != Some(phantom)),
            "the macro-only closure member {phantom} never appears as a scheduled unit"
        );
    }
    let warm = build_json(&dir, &cache);
    assert!(
        units_of(&warm).iter().all(|unit| !unit
            .get("rebuilt")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false)),
        "the warm build rebuilt nothing"
    );

    fs::remove_dir_all(&dir).unwrap();
}
