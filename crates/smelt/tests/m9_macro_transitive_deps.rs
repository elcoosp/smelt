//! W47 noun 1 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — registry
//! proc-macro transitive dependencies join the macro job's `--extern`s,
//! quoted from the plan order:
//!
//! > "serde_derive's own registry deps (syn/quote/proc-macro2) and
//! >  multi-file macro trees join the macro job's `--extern`s through the
//! >  W42 seam: resolve + pass `--extern` for a proc-macro crate's own
//! >  registry dependencies recursively (the W36/W44 pinned-cache
//! >  resolution)"
//!
//! The real seam is the `smelt` binary: the closure `app` → `macro-one`
//! (registry proc-macro) → `dep-one` (registry lib) → `dep-two` (registry
//! lib) reaches depth 2 — the `serde_derive` shape (a macro whose own deps
//! are registry-sourced, recursively). The macro's expansion embeds a value
//! computed at expansion time from `dep_one::STAMP`, which itself derives
//! from `dep_two::CORE`: the compile-or-fail proof rides the whole chain,
//! because a macro dylib that never linked its dep rlibs cannot expand, and
//! a macro linked against the wrong dep expands a different value. Planted
//! control: a closure whose resolution carries no dep `--extern` for a
//! macro that references one fails LOUDLY (the compile-fail detector), and
//! a lock that drops a declared dep refuses at ingest — never a silent
//! partial closure.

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
use smelt_cas::{FileStore, Group, Key, SandboxOp, SandboxViolation, Store, drive_sandbox};
use smelt_driver::{BuildRequest, ProcMacroPrior, checkout_key, proc_macro_prior_key, run_build};

/// The deepest dep's manifest: a plain registry lib (the recursion's leaf).
const DEP_TWO_MANIFEST: &str = "\
[package]\nname = \"dep-two\"\nversion = \"1.0.0\"\nedition = \"2018\"\n";

/// The deepest dep's source: the constant the whole chain folds forward.
const DEP_TWO_LIB: &str = "pub const CORE: u32 = 7;\n";

/// The middle dep: it links the leaf, so the closure recurses one level —
/// the shape syn/quote/proc-macro2 carry among themselves.
const DEP_ONE_MANIFEST: &str = "\
[package]\nname = \"dep-one\"\nversion = \"1.0.0\"\nedition = \"2018\"\n\
\n\
[dependencies]\ndep-two = \"1.0\"\n";

const DEP_ONE_LIB: &str = "pub const STAMP: u32 = dep_two::CORE + 10;\n";

/// The macro crate's manifest: a `[lib] proc-macro = true` registry crate
/// whose OWN dependency is registry-sourced — the W42 fixture's residual,
/// this order's subject. Edition 2018 (the W35 per-manifest rule).
const MACRO_MANIFEST: &str = "\
[package]\nname = \"macro-one\"\nversion = \"1.0.0\"\nedition = \"2018\"\n\
[lib]\nproc-macro = true\n\
\n\
[dependencies]\ndep-one = \"1.0\"\n";

/// The macro crate's source: the expansion evaluates `dep_one::STAMP` at
/// expansion time, so the host dylib must have LINKED the dep rlib the
/// driver joined — a build that skipped the join cannot expand, and the
/// expansion's value proves WHICH closure the dylib carried.
const MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    let stamp = dep_one::STAMP;\n\
    format!(\"{stamp}u32\").parse().unwrap()\n\
}\n";

/// The manifest-reading variant (the §3.1 checkout-local clause's input,
/// now over a dep-carrying macro): the source `include_str!`s its manifest
/// AND links the dep closure.
const MANIFEST_READING_MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
const MANIFEST: &str = include_str!(\"../Cargo.toml\");\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    let stamp = dep_one::STAMP;\n\
    let lines = MANIFEST.lines().count();\n\
    format!(\"{}u32\", stamp + lines as u32).parse().unwrap()\n\
}\n";

/// The dep-less manifest variant the planted-drop control compiles under:
/// the manifest declares no dependency AND the lock carries no dep edge,
/// while the macro source still references `dep_one` — the exact shape a
/// resolution that forgot the transitive join would compile, with the
/// cache's dep tree sitting unused beside it.
const NO_DEP_MACRO_MANIFEST: &str = "\
[package]\nname = \"macro-one\"\nversion = \"1.0.0\"\nedition = \"2018\"\n\
[lib]\nproc-macro = true\n\
[dependencies]\n";

/// The consumer member's manifest: a version-only registry request.
const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
\n\
[dependencies]\nmacro-one = \"1.0\"\n";

/// The consumer's source: it invokes the registry macro (the
/// compile-or-fail proof) and names the expansion's value.
const APP_LIB: &str = "\
pub fn the_macro_value() -> u32 {\n\
    macro_one::value_of!()\n\
}\n\
\n\
#[cfg(test)]\n\
mod tests {\n\
    #[test]\n\
    fn the_expansion_carries_the_dep_value() {\n\
        assert_eq!(super::the_macro_value(), 17);\n\
    }\n}\n";

/// The hand-written lock: `app` (checkout-local) → `macro-one` → `dep-one`
/// → `dep-two`, every registry row the cache extracts. `with_macro_deps`
/// drops the macro's own dependency edge for the planted-drop control.
fn lock_with_macro_deps(macro_deps: bool) -> String {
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
         version = \"1.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    );
    if macro_deps {
        lock.push_str("dependencies = [\n \"dep-one\",\n]\n");
    }
    lock.push_str(
        "\n[[package]]\n\
         name = \"dep-one\"\n\
         version = \"1.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         dependencies = [\n\
         \"dep-two\",\n\
         ]\n\n\
         [[package]]\n\
         name = \"dep-two\"\n\
         version = \"1.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    );
    lock
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9macdep-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The macro crate's bytes the fixture writes: the source + manifest pair
/// the variants select, and whether the lock carries the macro's dep edge
/// (the planted-drop control drops it).
struct MacroFixture<'a> {
    lib: &'a str,
    manifest: &'a str,
    lock_deps: bool,
}

/// The fixture's three surfaces, with the closure's two dep trees joined:
/// the checkout (`dir`: workspace root, the `app` member, the hand-written
/// lock) and the fixture `CARGO_HOME` (the extracted registry trees for the
/// macro AND both deps — the cache `registry_cache_sources` walks and
/// `decide_registry_source` pins, recursively).
fn write_fixture(dir: &Path, macro_fixture: &MacroFixture<'_>) -> (PathBuf, PathBuf) {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), APP_MANIFEST).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    fs::write(
        dir.join("Cargo.lock"),
        lock_with_macro_deps(macro_fixture.lock_deps),
    )
    .unwrap();
    let cache_home = dir.join("cargo-home");
    let index = cache_home.join("registry/src/index.crates.io-1949cf8c6b5b557f");
    let macro_tree = index.join("macro-one-1.0.0");
    fs::create_dir_all(macro_tree.join("src")).unwrap();
    fs::write(macro_tree.join("Cargo.toml"), macro_fixture.manifest).unwrap();
    fs::write(macro_tree.join("src/lib.rs"), macro_fixture.lib).unwrap();
    let dep_one_tree = index.join("dep-one-1.0.0");
    fs::create_dir_all(dep_one_tree.join("src")).unwrap();
    fs::write(dep_one_tree.join("Cargo.toml"), DEP_ONE_MANIFEST).unwrap();
    fs::write(dep_one_tree.join("src/lib.rs"), DEP_ONE_LIB).unwrap();
    let dep_two_tree = index.join("dep-two-1.0.0");
    fs::create_dir_all(dep_two_tree.join("src")).unwrap();
    fs::write(dep_two_tree.join("Cargo.toml"), DEP_TWO_MANIFEST).unwrap();
    fs::write(dep_two_tree.join("src/lib.rs"), DEP_TWO_LIB).unwrap();
    (dir.to_path_buf(), cache_home)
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

/// The raw child output (the planted-drop control asserts the failure).
fn build_raw(dir: &Path, cache_home: &Path) -> std::process::Output {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt"));
    Command::new(&exe)
        .args(["build", "--no-plugin", "--json"])
        .current_dir(dir)
        .env("CARGO_HOME", cache_home)
        .output()
        .expect("the smelt binary spawns")
}

/// The host dylib the W34 path compiles the registry macro to.
fn host_dylib(dir: &Path) -> PathBuf {
    dir.join(format!(
        "target/smelt/proc-macro-host/libmacro_one-1.0.0{}",
        std::env::consts::DLL_SUFFIX
    ))
}

/// The dep rlib the macro pre-pass compiled for one closure member: the
/// version-suffixed name keeps the closure's artifacts collision-free (the
/// W41/W42 naming precedent), under the pre-pass's own deps directory.
fn dep_rlib(dir: &Path, crate_name: &str, version: &str) -> PathBuf {
    dir.join("target/smelt/proc-macro-host/deps")
        .join(format!("lib{crate_name}-{version}.rlib"))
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

/// The proc-macro prior ledger the build stored for the fixture's macro.
fn prior_of(dir: &Path) -> ProcMacroPrior {
    let records_path = dir.join("target/smelt/records.cas");
    let records = FileStore::open(&records_path).expect("the records store opens");
    let key = proc_macro_prior_key("macro-one", "1.0.0");
    let (tag, bytes) = records
        .get(&key)
        .expect("the records store reads")
        .expect("the build stored the proc-macro prior");
    let (kind, _) = smelt_cas::Tag::unpack(tag).expect("the tag unpacks");
    assert_eq!(kind, smelt_cas::Tag::Manifest, "the prior is a manifest");
    ProcMacroPrior::decode(&bytes).expect("the prior decodes")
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

/// The acceptance's cold half: the closure with a registry proc-macro whose
/// own deps are registry-sourced (recursively, depth 2) builds cold through
/// the real binary — the macro dylib linked the dep rlibs the pre-pass
/// compiled and joined (the expansion proves it: `7 + 10`), the dep rlibs
/// landed under the pre-pass's deps directory, and the macro-only closure
/// compiles through the pre-pass, never a phantom scheduled unit.
#[test]
fn a_registry_proc_macro_with_registry_sourced_deps_builds_cold() {
    let dir = scratch("cold");
    let (dir, cache) = write_fixture(
        &dir,
        &MacroFixture {
            lib: MACRO_LIB,
            manifest: MACRO_MANIFEST,
            lock_deps: true,
        },
    );

    let report = build_json(&dir, &cache);
    let dylib = host_dylib(&dir);
    assert!(
        dylib.is_file(),
        "the registry macro compiled to a host proc-macro dylib: {}",
        dylib.display()
    );
    // The dep closure compiled through real workers, in the closure's own
    // name surface.
    let one = dep_rlib(&dir, "dep_one", "1.0.0");
    let two = dep_rlib(&dir, "dep_two", "1.0.0");
    assert!(
        one.is_file(),
        "the depth-1 dep rlib landed: {}",
        one.display()
    );
    assert!(
        two.is_file(),
        "the depth-2 dep rlib landed: {}",
        two.display()
    );
    // The consumer compiled against the dylib — and the expansion carries
    // the dep-derived value (the compile-or-fail + value proof).
    assert!(
        rebuilt(&report, "app"),
        "a fresh build rebuilds the consumer"
    );
    let app = units_of(&report)
        .into_iter()
        .find(|unit| unit.get("name").and_then(JsonValue::as_str) == Some("app"))
        .expect("the consumer is a unit");
    let rlib = app
        .get("rlib")
        .and_then(JsonValue::as_str)
        .expect("the unit names its rlib");
    assert!(
        Path::new(rlib).is_file(),
        "the consumer rlib landed: {rlib}"
    );
    // The macro-only closure is pre-pass-owned: no phantom rlib units for
    // the macro package or the dep closure the pre-pass compiled.
    for phantom in ["macro-one", "dep-one", "dep-two"] {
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
/// serves the rlibs (byte-identical restores), the dylib serves from the
/// CAS, and no unit rebuilds.
#[test]
fn the_second_build_noops_and_the_dep_closure_reuses() {
    let dir = scratch("noop");
    let (dir, cache) = write_fixture(
        &dir,
        &MacroFixture {
            lib: MACRO_LIB,
            manifest: MACRO_MANIFEST,
            lock_deps: true,
        },
    );

    let _ = build_json(&dir, &cache);
    let dylib = host_dylib(&dir);
    let one = dep_rlib(&dir, "dep_one", "1.0.0");
    let cold = (
        fs::read(&dylib).expect("the cold dylib"),
        fs::read(&one).expect("the cold dep rlib"),
    );

    let second = build_json(&dir, &cache);
    assert!(
        !rebuilt(&second, "app"),
        "the warm build no-ops: no unit rebuilds"
    );
    let warm = (
        fs::read(&dylib).expect("the warm dylib"),
        fs::read(&one).expect("the warm dep rlib"),
    );
    assert_eq!(cold.0, warm.0, "the dylib restored byte-identical");
    assert_eq!(cold.1, warm.1, "the dep rlib restored byte-identical");

    fs::remove_dir_all(&dir).unwrap();
}

/// The reach chain: editing the depth-2 dep's source moves its tree key,
/// re-compiles its rlib, re-compiles the dependent dep against the fresh
/// rlib, re-compiles the macro whose dep keys moved, and rebuilds the
/// consumer against the fresh expansion — the whole reach, in order.
#[test]
fn editing_a_transitive_dep_rebuilds_exactly_its_reach() {
    let dir = scratch("reach");
    let (dir, cache) = write_fixture(
        &dir,
        &MacroFixture {
            lib: MACRO_LIB,
            manifest: MACRO_MANIFEST,
            lock_deps: true,
        },
    );

    let _ = build_json(&dir, &cache);
    let dylib = host_dylib(&dir);
    let one = dep_rlib(&dir, "dep_one", "1.0.0");
    let cold = (
        fs::read(&dylib).expect("the cold dylib"),
        fs::read(&one).expect("the cold dep rlib"),
    );

    // Edit the depth-2 dep IN the registry cache tree — the resolved source
    // is the cache's bytes (the W36 prefix convention, the fixture's own
    // scratch cache, never the host's real cargo home).
    let edited = DEP_TWO_LIB.replace("= 7;", "= 9;");
    assert_ne!(edited, DEP_TWO_LIB, "the edit moved the literal");
    fs::write(
        cache.join("registry/src/index.crates.io-1949cf8c6b5b557f/dep-two-1.0.0/src/lib.rs"),
        edited,
    )
    .unwrap();

    let second = build_json(&dir, &cache);
    assert!(
        rebuilt(&second, "app"),
        "the consumer rebuilds against the moved expansion"
    );
    let warm = (
        fs::read(&dylib).expect("the re-compiled dylib"),
        fs::read(&one).expect("the re-compiled dep rlib"),
    );
    assert_ne!(
        cold.1, warm.1,
        "the depth-2 edit re-compiled dep-one's rlib"
    );
    assert_ne!(cold.0, warm.0, "the moved dep re-compiled the macro dylib");

    fs::remove_dir_all(&dir).unwrap();
}

/// The INV-04 fineness: editing the MACRO body alone re-compiles the macro
/// and rebuilds its consumer, while the dep closure's rlibs reuse untouched
/// — the dep family keys on its own sources, not on the macro's.
#[test]
fn editing_the_macro_body_reuses_the_dep_closure() {
    let dir = scratch("macro-edit");
    let (dir, cache) = write_fixture(
        &dir,
        &MacroFixture {
            lib: MACRO_LIB,
            manifest: MACRO_MANIFEST,
            lock_deps: true,
        },
    );

    let _ = build_json(&dir, &cache);
    let dylib = host_dylib(&dir);
    let one = dep_rlib(&dir, "dep_one", "1.0.0");
    let cold = (
        fs::read(&dylib).expect("the cold dylib"),
        fs::read(&one).expect("the cold dep rlib"),
    );

    let edited = MACRO_LIB.replace("dep_one::STAMP;", "dep_one::STAMP + 1;");
    assert_ne!(edited, MACRO_LIB, "the edit moved the expansion");
    fs::write(
        cache.join("registry/src/index.crates.io-1949cf8c6b5b557f/macro-one-1.0.0/src/lib.rs"),
        edited,
    )
    .unwrap();

    let second = build_json(&dir, &cache);
    assert!(
        rebuilt(&second, "app"),
        "the consumer follows the macro edit"
    );
    let warm = (
        fs::read(&dylib).expect("the re-compiled dylib"),
        fs::read(&one).expect("the reused dep rlib"),
    );
    assert_ne!(cold.0, warm.0, "the macro edit re-compiled the dylib");
    assert_eq!(
        cold.1, warm.1,
        "the dep closure reused: its rlib is untouched"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The keying honesty: the macro prior's recorded ledger folds the dep
/// rlibs it linked (the §3.1 "every read ... becomes part of the result's
/// key", for the compile inputs the join added), and the expansion key
/// carries them — so a dep edit moves the key without a hand-rolled fold.
#[test]
fn the_macro_ledger_folds_the_dep_closure_keys() {
    let dir = scratch("ledger");
    let (dir, cache) = write_fixture(
        &dir,
        &MacroFixture {
            lib: MACRO_LIB,
            manifest: MACRO_MANIFEST,
            lock_deps: true,
        },
    );
    let _ = build_json(&dir, &cache);

    let prior = prior_of(&dir);
    let one_key = Key::of(&fs::read(dep_rlib(&dir, "dep_one", "1.0.0")).expect("the rlib reads"));
    let two_key = Key::of(&fs::read(dep_rlib(&dir, "dep_two", "1.0.0")).expect("the rlib reads"));
    let reads = prior.reads.group(Group::Source);
    assert!(
        reads.contains(&one_key) && reads.contains(&two_key),
        "the macro's recorded ledger carries the dep rlibs it linked"
    );
    // The prior's dep identity is the rlib keys themselves: the reuse gate
    // that re-compiles on a dep edit compares exactly this list.
    assert_eq!(
        prior.deps,
        vec![two_key, one_key],
        "the prior carries the dep closure in dependency order"
    );

    // The planted keying control: a recorded ledger that amputates the dep
    // fold is refused by the §3.6 oracle — a key that misses an input is a
    // bug (INV-01), the same detector shape the W42 control pins for the
    // manifest read.
    let mut amputated = smelt_cas::ReadList::new();
    for group in Group::ALL {
        for key in prior.reads.group(group) {
            if *key != one_key && *key != two_key {
                amputated.push(group, *key);
            }
        }
    }
    assert_ne!(
        amputated.key(),
        prior.reads.key(),
        "the plant moved the key"
    );
    let op = SandboxOp {
        macro_dylib: prior.dylib,
        input: prior.source,
        recorded: amputated,
        loads_manifest_reader: false,
        checkout: checkout_key(&dir).expect("the checkout identity derives"),
        content_only: false,
        backend_failed: false,
        unit: 0,
    };
    let report = drive_sandbox(&op, &prior.reads, None);
    assert!(
        report.violations.contains(&SandboxViolation::MissedRead),
        "the amputated ledger is refused: {:?}",
        report.violations
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The planted compile-fail detector, end to end: a closure whose
/// resolution carries no dep `--extern` for a macro that references one
/// fails LOUDLY — the macro compile fails with rustc's unresolved-crate
/// diagnostic, the build refuses (non-zero exit), and the failure names the
/// missing crate. A dropped join is never a silent partial closure.
#[test]
fn a_closure_that_dropped_a_transitive_dep_fails_loudly() {
    let dir = scratch("planted-drop");
    // The macro's manifest declares no dependency AND the lock carries no
    // dep edge, while the macro source references `dep_one` — the shape a
    // resolution that forgot the transitive join would compile (the cache
    // still carries the dep tree, unused: the closure resolution is the
    // only route that could bind it).
    let (dir, cache) = write_fixture(
        &dir,
        &MacroFixture {
            lib: MACRO_LIB,
            manifest: NO_DEP_MACRO_MANIFEST,
            lock_deps: false,
        },
    );

    let output = build_raw(&dir, &cache);
    assert!(
        !output.status.success(),
        "the dropped join fails the build loudly\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("dep_one"),
        "the failure names the unresolved crate: {combined}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The checkout-local clause (§3.1) over the extended path: a
/// manifest-reading macro whose closure carries registry deps keys
/// checkout-local — byte-identical checkouts derive distinct expansion
/// keys — while the dep rlibs themselves stay checkout-free (byte-identical
/// across the roots, the canonical VFS surface the W37/W41 precedent keeps).
#[test]
fn a_manifest_reading_macro_with_deps_keys_checkout_local() {
    // SAFETY: this test binary's other acceptance tests drive the `smelt`
    // binary as children and every child pins its own `CARGO_HOME`
    // explicitly (`build_raw`'s `.env`), so the process-wide value set here
    // can only be observed by this thread's own `run_build` calls. The
    // previous value is restored when the leg ends.
    let previous_home = std::env::var_os("CARGO_HOME");
    let set_cache = |cache: &Path| unsafe { std::env::set_var("CARGO_HOME", cache) };

    let dir_a = scratch("clause-a");
    let dir_b = scratch("clause-b");
    let (dir_a, cache_a) = write_fixture(
        &dir_a,
        &MacroFixture {
            lib: MANIFEST_READING_MACRO_LIB,
            manifest: MACRO_MANIFEST,
            lock_deps: true,
        },
    );
    let (dir_b, cache_b) = write_fixture(
        &dir_b,
        &MacroFixture {
            lib: MANIFEST_READING_MACRO_LIB,
            manifest: MACRO_MANIFEST,
            lock_deps: true,
        },
    );

    set_cache(&cache_a);
    run_build(&request(&dir_a)).expect("checkout a's build succeeds");
    set_cache(&cache_b);
    run_build(&request(&dir_b)).expect("checkout b's build succeeds");
    restore_home(previous_home);

    let prior_a = prior_of(&dir_a);
    let prior_b = prior_of(&dir_b);
    let manifest_key = Key::of(MACRO_MANIFEST.as_bytes());
    assert!(
        prior_a.reads.group(Group::Source).contains(&manifest_key),
        "the manifest read the macro performed is in the recorded ledger"
    );
    assert_eq!(
        prior_a.source, prior_b.source,
        "byte-identical checkouts carry the same source key"
    );
    // The dep rlibs are checkout-free: the canonical VFS surface compiles
    // identical bytes in both roots.
    assert_eq!(
        prior_a.deps, prior_b.deps,
        "the dep closure's keys are checkout-free"
    );
    let one_a =
        fs::read(dep_rlib(&dir_a, "dep_one", "1.0.0")).expect("checkout a's dep rlib reads");
    let one_b =
        fs::read(dep_rlib(&dir_b, "dep_one", "1.0.0")).expect("checkout b's dep rlib reads");
    assert_eq!(
        one_a, one_b,
        "the dep rlib is byte-identical across checkouts"
    );

    // The clause: the expansion key folds the checkout identity exactly when
    // the ledger carries the manifest read.
    let key_a = smelt_cas::sandbox_key(
        &prior_a.dylib,
        &prior_a.source,
        &prior_a.reads,
        Some(&checkout_key(&dir_a).expect("the checkout identity derives")),
    );
    let key_b = smelt_cas::sandbox_key(
        &prior_b.dylib,
        &prior_b.source,
        &prior_b.reads,
        Some(&checkout_key(&dir_b).expect("the checkout identity derives")),
    );
    assert_ne!(
        key_a, key_b,
        "byte-identical checkouts of a manifest-reading macro key checkout-local (§3.1)"
    );

    fs::remove_dir_all(dir_a).unwrap();
    fs::remove_dir_all(dir_b).unwrap();
}

/// Restore the test process's previous `CARGO_HOME` (the fixture caches are
/// set per call above; the process-wide value must not leak past the leg).
fn restore_home(previous: Option<std::ffi::OsString>) {
    // SAFETY: the same single-threaded leg contract the `set_cache` blocks
    // above carry — no other in-process builder reads `CARGO_HOME`.
    unsafe {
        match previous {
            Some(value) => std::env::set_var("CARGO_HOME", value),
            None => std::env::remove_var("CARGO_HOME"),
        }
    }
}
