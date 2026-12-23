//! M1 acceptance — the §3.1 checkout-local macro's own dependency closure,
//! the plan's first-named residual, quoted from `docs/ARCHITECTURE.md` §5
//! (the W47 row's named-residual list, carried by the W48/W50 rows and the
//! W50 final state's queue):
//!
//! > "a CHECKOUT-LOCAL macro's own dependencies are scheduled-slice units
//! >  whose rlibs do not exist at pre-pass time (the macro compiles dep-less
//! >  and fails loudly — the detector's shape)"
//!
//! > "the named residuals (the checkout-local macro-dep boundary, the
//! >  per-macro closure dedup, the pre-pass multi-version disambiguation)
//! >  and the REF-MAC lanes are the next session's eligible work."
//!
//! The real seam is the `smelt` binary: a workspace member whose
//! `[lib] proc-macro = true` manifest declares a REGISTRY-sourced dependency
//! compiles that closure in the pre-pass (the W47 machinery the registry
//! macro half rides — the lock resolves the member, the pinned cache tree
//! compiles through a real worker, the rlib joins the macro job's
//! `--extern` + `-L`), the dylib links it, and the consumer's expansion
//! carries the dep-derived value. The macro itself keys §3.1
//! checkout-local (it `include_str!`s its manifest); the dep closure's
//! input identity stays checkout-free. Planted controls: a declared dep the
//! lock drops refuses loudly naming the dep (never a silent dep-less
//! compile), and a workspace-sourced dep refuses naming the boundary (the
//! member is a scheduled-slice unit; never a guessed binding).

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
    BuildRequest, MacroDepPrior, ProcMacroOutcome, ProcMacroPrior, macro_dep_prior_key,
    proc_macro_prior_key, run_build,
};

/// The dep's manifest: a plain registry lib (the closure's leaf — the
/// `quote`-beside-a-macro shape a workspace macro really carries).
const DEP_ONE_MANIFEST: &str =
    "[package]\nname = \"dep-one\"\nversion = \"1.0.0\"\nedition = \"2018\"\n";

/// The dep's source: the constant the macro's expansion folds — the value
/// proof rides it (a dylib linked against a different closure computes a
/// different value).
const DEP_ONE_LIB: &str = "pub const STAMP: u32 = 7;\n";

/// The checkout-local macro's manifest — a WORKSPACE MEMBER (its bytes live
/// in the checkout, not the registry cache) that declares a registry dep.
/// Nine lines (the expansion folds the manifest's line count, so the value
/// proof pins the whole surface: the dep link AND the §3.1 manifest read).
const MACRO_MANIFEST: &str = "\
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

/// The macro crate's source: it `include_str!`s its manifest (the §3.1
/// manifest-reader classification's input — the checkout-local key) AND
/// evaluates `dep_one::STAMP` at expansion time, so the host dylib must
/// have LINKED the dep rlib the pre-pass compiled and joined — a build that
/// skipped the closure cannot expand, and the expansion's value proves
/// WHICH closure the dylib carried.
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

/// The consumer's manifest: it depends on the macro the way a real
/// workspace consumer does.
const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
\n\
[dependencies]\nmacro-one = { path = \"../macro-one\" }\n";

/// The consumer's source: it invokes the macro in a const context and pins
/// the expansion's value (dep 7 + the manifest's 10 lines = 17). A build
/// that served the wrong closure (or no closure — the expansion cannot even
/// resolve `dep_one`) fails this compile, never silently.
const APP_LIB: &str = "\
pub const THE_VALUE: u32 = macro_one::value_of!();\n\
\n\
const _VALUE_PROOF: [(); 17] = [(); THE_VALUE as usize];\n";

/// The workspace member the workspace-dep boundary control adds: a plain
/// lib the macro declares as a path dep — the shape whose rlib does not
/// exist at pre-pass time.
const HELPER_MANIFEST: &str =
    "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const HELPER_LIB: &str = "pub fn aid() -> u32 {\n    1\n}\n";

/// The macro manifest the workspace-dep control writes: the registry dep
/// AND the workspace path dep.
const MACRO_WITH_WORKSPACE_DEP_MANIFEST: &str = "\
[package]\n\
name = \"macro-one\"\n\
version = \"0.1.0\"\n\
edition = \"2018\"\n\
\n\
[lib]\n\
proc-macro = true\n\
\n\
[dependencies]\n\
dep-one = \"1.0\"\n\
helper = { path = \"../helper\" }\n";

/// The hand-written lock: `app` → `macro-one` (the checkout-local member,
/// no source row) → `dep-one` (registry). `with_dep_one` drops the dep's
/// row for the planted lock control.
fn lock_for(with_dep_one: bool, with_helper: bool) -> String {
    let mut lock = String::from(
        "# This file is automatically @generated by Cargo.\n\
         # It is not intended for manual editing.\n\
         version = 4\n\n\
         [[package]]\n\
         name = \"app\"\n\
         version = \"0.1.0\"\n\
         dependencies = [\n\
         \"macro-one\",\n\
         ]\n\n\
         [[package]]\n\
         name = \"macro-one\"\n\
         version = \"0.1.0\"\n\
         dependencies = [\n\
         \"dep-one\",\n",
    );
    if with_helper {
        lock.push_str(" \"helper\",\n");
    }
    lock.push_str("]\n\n");
    if with_helper {
        lock.push_str(
            "[[package]]\n\
             name = \"helper\"\n\
             version = \"0.1.0\"\n\n",
        );
    }
    if with_dep_one {
        lock.push_str(
            "[[package]]\n\
             name = \"dep-one\"\n\
             version = \"1.0.0\"\n\
             source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        );
    }
    lock
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9ckmac-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// What the fixture writes for one checkout: the macro variant's manifest
/// selects between the registry-dep shape and the workspace-dep control.
struct Fixture<'a> {
    macro_manifest: &'a str,
    lock: String,
}

/// Write the fixture checkout: the workspace root with BOTH members in the
/// checkout (the macro is a member, never a cache tree), the hand-written
/// lock, and the fixture `CARGO_HOME` carrying the dep's pinned cache tree.
fn write_checkout(dir: &Path, fixture: &Fixture<'_>) -> PathBuf {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"macro-one\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), APP_MANIFEST).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    let mac = dir.join("macro-one");
    fs::create_dir_all(mac.join("src")).unwrap();
    fs::write(mac.join("Cargo.toml"), fixture.macro_manifest).unwrap();
    fs::write(mac.join("src/lib.rs"), MACRO_LIB).unwrap();
    fs::write(dir.join("Cargo.lock"), &fixture.lock).unwrap();
    let cache_home = dir.join("cargo-home");
    let index = cache_home.join("registry/src/index.crates.io-1949cf8c6b5b557f");
    let dep_tree = index.join("dep-one-1.0.0");
    fs::create_dir_all(dep_tree.join("src")).unwrap();
    fs::write(dep_tree.join("Cargo.toml"), DEP_ONE_MANIFEST).unwrap();
    fs::write(dep_tree.join("src/lib.rs"), DEP_ONE_LIB).unwrap();
    cache_home
}

/// Drive the REAL binary: `smelt build --no-plugin --json` as a spawned
/// child at `dir`, `CARGO_HOME` pinned to the fixture cache. Returns the
/// parsed JSON object; a non-zero exit fails with the child's output quoted.
fn build_json(dir: &Path, cache_home: &Path) -> JsonValue {
    let output = build_raw(dir, cache_home);
    assert!(
        output.status.success(),
        "the build succeeded\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    JsonValue::parse(stdout.trim()).expect("the build prints one JSON object")
}

/// The raw child output (the refusal controls assert the failure).
fn build_raw(dir: &Path, cache_home: &Path) -> std::process::Output {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt"));
    Command::new(&exe)
        .args(["build", "--no-plugin", "--json"])
        .current_dir(dir)
        .env("CARGO_HOME", cache_home)
        .output()
        .expect("the smelt binary spawns")
}

/// The host dylib the W34 path compiles the checkout-local macro to (the
/// version-suffixed name the W42 precedent keeps).
fn host_dylib(dir: &Path) -> PathBuf {
    dir.join(format!(
        "target/smelt/proc-macro-host/libmacro_one-0.1.0{}",
        std::env::consts::DLL_SUFFIX
    ))
}

/// The dep rlib the pre-pass compiled for the closure member: the
/// version-suffixed name (the W41/W42 naming precedent), under the
/// pre-pass's own deps directory.
fn dep_rlib(dir: &Path) -> PathBuf {
    dir.join("target/smelt/proc-macro-host/deps")
        .join("libdep_one-1.0.0.rlib")
}

/// The in-process request the checkout-local leg drives (the m7
/// precedent's own flow): the driver binary pinned beside the `smelt`
/// binary, two workers, the stock dev profile.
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
/// `registry_proc_macro_demo` precedent) — the resolution reads the env
/// var, never a parameter.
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
fn macro_prior_of(dir: &Path) -> ProcMacroPrior {
    let records =
        FileStore::open(&dir.join("target/smelt/records.cas")).expect("the records store opens");
    let key = proc_macro_prior_key("macro-one", "0.1.0");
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

/// The acceptance's cold half: a CHECKOUT-LOCAL proc-macro whose manifest
/// declares a registry-sourced dep builds cold through the real binary —
/// the dep rlib compiled through a real worker into the pre-pass's deps
/// directory, the macro dylib linked it (the expansion's value proof pins
/// the closure: dep 7 + 10 manifest lines = 17), the consumer compiled, and
/// the macro-only closure never scheduled a phantom unit.
#[test]
fn a_checkout_local_macro_with_a_registry_dep_builds_cold() {
    let dir = scratch("cold");
    let cache = write_checkout(
        &dir,
        &Fixture {
            macro_manifest: MACRO_MANIFEST,
            lock: lock_for(true, false),
        },
    );

    let report = build_json(&dir, &cache);
    let dylib = host_dylib(&dir);
    assert!(
        dylib.is_file(),
        "the checkout-local macro compiled to a host proc-macro dylib: {}",
        dylib.display()
    );
    let rlib = dep_rlib(&dir);
    assert!(
        rlib.is_file(),
        "the dep closure's rlib landed under the pre-pass deps dir: {}",
        rlib.display()
    );
    assert!(
        rebuilt(&report, "app"),
        "a fresh build rebuilds the consumer"
    );
    // The macro-only closure is pre-pass-owned: no phantom rlib units for
    // the macro package or its dep closure.
    for phantom in ["macro-one", "dep-one"] {
        assert!(
            units_of(&report)
                .into_iter()
                .all(|unit| unit.get("package").and_then(JsonValue::as_str) != Some(phantom)),
            "the macro-only closure member {phantom} never appears as a scheduled unit"
        );
    }

    fs::remove_dir_all(&dir).unwrap();
}

/// The warm half: the second build is a no-op — the dep closure's ledger
/// serves the rlib, the dylib serves from the CAS, and no unit rebuilds.
#[test]
fn the_warm_build_noops_and_the_closure_restores_from_the_ledger() {
    let dir = scratch("noop");
    let cache = write_checkout(
        &dir,
        &Fixture {
            macro_manifest: MACRO_MANIFEST,
            lock: lock_for(true, false),
        },
    );

    build_json(&dir, &cache);
    let cold_dylib = fs::read(host_dylib(&dir)).expect("the cold dylib reads");
    let cold_rlib = fs::read(dep_rlib(&dir)).expect("the cold rlib reads");

    let report = build_json(&dir, &cache);
    assert!(
        units_of(&report).iter().all(|unit| !unit
            .get("rebuilt")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false)),
        "the warm build rebuilt nothing"
    );
    let warm_dylib = fs::read(host_dylib(&dir)).expect("the warm dylib reads");
    let warm_rlib = fs::read(dep_rlib(&dir)).expect("the warm rlib reads");
    assert_eq!(
        cold_dylib, warm_dylib,
        "the dylib served byte-identical from the CAS"
    );
    assert_eq!(
        cold_rlib, warm_rlib,
        "the dep rlib served byte-identical from the ledger"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The reach half: a dep edit (the cache tree's source — the dep's own
/// identity) re-compiles exactly its reach — the dep rlib's bytes move, the
/// macro dylib recompiles with its own source untouched (the ledger's dep
/// keys moved), and the consumer rebuilds with the new expansion value.
#[test]
fn a_dep_edit_recompiles_exactly_its_reach() {
    let dir = scratch("edit");
    let cache = write_checkout(
        &dir,
        &Fixture {
            macro_manifest: MACRO_MANIFEST,
            lock: lock_for(true, false),
        },
    );

    build_json(&dir, &cache);
    let cold_dylib = fs::read(host_dylib(&dir)).expect("the cold dylib reads");
    let cold_rlib = fs::read(dep_rlib(&dir)).expect("the cold rlib reads");
    let cold_prior = macro_prior_of(&dir);

    // The dep edit: the cache tree's source moves (STAMP 7 → 11). The
    // consumer's value proof moves with it (17 → 21) — the expansion value
    // is the dep-derived fact the proof pins.
    let dep_lib = cache
        .join("registry/src/index.crates.io-1949cf8c6b5b557f")
        .join("dep-one-1.0.0/src/lib.rs");
    fs::write(&dep_lib, "pub const STAMP: u32 = 11;\n").unwrap();
    let app_lib = dir.join("app/src/lib.rs");
    fs::write(
        &app_lib,
        "pub const THE_VALUE: u32 = macro_one::value_of!();\n\nconst _VALUE_PROOF: [(); 21] = [(); THE_VALUE as usize];\n",
    )
    .unwrap();

    let report = build_json(&dir, &cache);
    let warm_dylib = fs::read(host_dylib(&dir)).expect("the warm dylib reads");
    let warm_rlib = fs::read(dep_rlib(&dir)).expect("the warm rlib reads");
    assert_ne!(cold_rlib, warm_rlib, "the dep edit recompiled the dep rlib");
    assert_ne!(
        cold_dylib, warm_dylib,
        "the dep edit reached the macro dylib (the expansion carries the new stamp)"
    );
    let warm_prior = macro_prior_of(&dir);
    assert_ne!(
        cold_prior.dylib, warm_prior.dylib,
        "the ledger's dylib key moved with the dep edit"
    );
    assert_ne!(
        cold_prior.deps, warm_prior.deps,
        "the ledger's dep-closure keys moved with the dep edit"
    );
    assert!(rebuilt(&report, "app"), "the dep edit reached the consumer");

    fs::remove_dir_all(&dir).unwrap();
}

/// The §3.1 clause over the dep-carrying macro: two byte-identical
/// checkouts derive distinct expansion keys (the macro reads its manifest,
/// so its key folds the checkout identity), while the dep closure's input
/// identity stays checkout-free (the dep rlib is a content-keyed artifact,
/// identical in every checkout).
#[test]
fn a_manifest_reading_checkout_macro_keys_checkout_local_with_checkout_free_dep_rlibs() {
    let first = scratch("clause-first");
    let second = scratch("clause-second");
    let fixture = Fixture {
        macro_manifest: MACRO_MANIFEST,
        lock: lock_for(true, false),
    };
    // Two byte-identical checkouts: the same fixture bytes in two roots,
    // each with its own fixture cache (a fresh checkout of the same tree).
    let cache_a = write_checkout(&first, &fixture);
    let cache_b = write_checkout(&second, &fixture);

    let (outcome_a, prior_a, dep_a) = with_cache(&cache_a, || {
        let report = run_build(&request(&first)).expect("the first checkout builds");
        (
            report
                .proc_macros
                .into_iter()
                .next()
                .expect("the macro ran"),
            macro_prior_of(&first),
            dep_prior_of(&first),
        )
    });
    let (outcome_b, dep_b) = with_cache(&cache_b, || {
        let report = run_build(&request(&second)).expect("the second checkout builds");
        (
            report
                .proc_macros
                .into_iter()
                .next()
                .expect("the macro ran"),
            dep_prior_of(&second),
        )
    });

    let assert_local = |outcome: &ProcMacroOutcome, label: &str| {
        assert!(
            outcome.checkout_local,
            "{label}: the manifest-reading macro keys checkout-local"
        );
        assert!(outcome.ran, "{label}: the macro compiled this build");
        assert!(
            outcome.violations.is_empty(),
            "{label}: no sandbox violations on an honest run"
        );
    };
    assert_local(&outcome_a, "the first checkout");
    assert_local(&outcome_b, "the second checkout");
    assert_ne!(
        outcome_a.key, outcome_b.key,
        "byte-identical checkouts derive distinct expansion keys (the §3.1 clause)"
    );
    assert_eq!(
        dep_a.source, dep_b.source,
        "the dep closure's input identity is checkout-free"
    );
    assert_eq!(
        prior_a.deps.len(),
        1,
        "the macro prior folds the dep closure's rlib key"
    );

    fs::remove_dir_all(&first).unwrap();
    fs::remove_dir_all(&second).unwrap();
}

/// Planted control (a): a declared dep the LOCK drops refuses loudly naming
/// the dep — the engine refuses the unresolvable declaration at ingest,
/// never a silent dep-less macro compile.
#[test]
fn a_declared_dep_the_lock_drops_refuses_loudly_naming_the_dep() {
    let dir = scratch("lock-drop");
    let cache = write_checkout(
        &dir,
        &Fixture {
            macro_manifest: MACRO_MANIFEST,
            lock: lock_for(false, false),
        },
    );

    let output = build_raw(&dir, &cache);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "the build refused\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("dep-one") || stdout.contains("dep-one"),
        "the refusal names the dropped dep\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// Planted control (b): a workspace-sourced dep refuses naming the boundary
/// — the member rides the scheduled slice, its rlib does not exist at
/// pre-pass time, and the engine refuses rather than compile the macro
/// dep-less or guess a binding.
#[test]
fn a_workspace_sourced_dep_refuses_naming_the_boundary() {
    let dir = scratch("workspace-dep");
    let cache = write_checkout(
        &dir,
        &Fixture {
            macro_manifest: MACRO_WITH_WORKSPACE_DEP_MANIFEST,
            lock: lock_for(true, true),
        },
    );
    let helper = dir.join("helper");
    fs::create_dir_all(helper.join("src")).unwrap();
    fs::write(helper.join("Cargo.toml"), HELPER_MANIFEST).unwrap();
    fs::write(helper.join("src/lib.rs"), HELPER_LIB).unwrap();

    let output = build_raw(&dir, &cache);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "the build refused\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("helper"),
        "the refusal names the workspace member\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        combined.contains("scheduled slice") || combined.contains("pre-pass"),
        "the refusal names the boundary\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    fs::remove_dir_all(&dir).unwrap();
}
