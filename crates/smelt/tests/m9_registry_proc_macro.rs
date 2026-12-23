//! W42 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — registry proc-
//! macro crates through the W34 host path, quoted from the plan order:
//!
//! > "**W42 · Registry proc-macro crates · L · smelt-driver:** registry-
//! >  sourced proc-macro crates build as host dylibs through the W34 path
//! >  and join the consumer's --extern. The named W37+ boundary.
//! >  Acceptance: a fixture closure with a registry proc-macro builds; edit
//! >  macro body ⇒ consumer rebuilds; the checkout-local key clause holds."
//!
//! The real seams (INV-07 — never a simulation): the built `smelt` binary
//! parses argv and drives the real build lifecycle as a spawned child
//! process; the driver's real worker processes compile the registry-sourced
//! macro crate to a host proc-macro dylib (stock rustc through the W34
//! `--crate-type proc-macro` path); the resolution rides the W36/W44
//! registry edge — the lock's pinned row against the local cargo registry
//! cache layout, isolated per test in a fixture `CARGO_HOME` the child
//! process inherits. The macro's expansion is a compile-or-fail proof: the
//! consumer's source invokes the macro, so if the host dylib never joined
//! the consumer's `--extern`, the build would fail — not assert.
//!
//! The fixture lock is hand-written (cargo cannot resolve a registry row
//! for a crate that exists only in the fixture cache — the same
//! by-content lock parsing the engine itself performs; the driver never
//! runs cargo). The planted control drives the `smelt_cas::drive_sandbox`
//! oracle over the REAL recorded ledger the build wrote, with one read
//! dropped from the key — the stale-expansion detector fires.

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
use smelt_cas::{
    FileStore, Group, Key, ReadList, SandboxOp, SandboxViolation, Store, drive_sandbox,
};
use smelt_driver::{BuildRequest, ProcMacroPrior, checkout_key, proc_macro_prior_key, run_build};

/// The macro crate's manifest, as the registry cache extracts it: the
/// `[lib] proc-macro = true` declaration the recognition keys on, edition
/// 2018 (the W35 per-manifest rule — a registry macro's compile carries the
/// edition its own manifest declares, never a guessed default).
const MACRO_MANIFEST: &str = "\
[package]\nname = \"macro-one\"\nversion = \"1.0.0\"\nedition = \"2018\"\n\
[lib]\nproc-macro = true\n\
[dependencies]\n";

/// The macro crate's source: a zero-dependency function-like macro whose
/// expansion is a literal (the edit test changes the literal, so a stale
/// expansion is observable in the recompiled dylib). No third-party deps —
/// the W34 compile job's `--extern proc_macro` sysroot resolution covers
/// the whole crate, and the fixture closure stays honest about the named
/// residual: a macro crate with its own registry dependencies (`serde_derive`'s
/// syn/quote/proc-macro2 shape) joins those `--extern`s through a further
/// seam, recorded in `docs/STATUS.md`, not faked here.
const MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    \"42u32\".parse().unwrap()\n\
}\n";

/// The manifest-reading macro variant (the §3.1 checkout-local clause's
/// input): the source `include_str!`s its own manifest — resolved through
/// the compile job's VFS table, the read lands in the recorded ledger, and
/// the expansion embeds a fact from the manifest so the read is real.
const MANIFEST_READING_MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
const MANIFEST: &str = include_str!(\"../Cargo.toml\");\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    let lines = MANIFEST.lines().count();\n\
    format!(\"{lines}u32\").parse().unwrap()\n\
}\n";

/// The consumer member's manifest: a version-only registry request — the
/// shape cargo writes for every real dependency, the shape the W36 slice
/// resolved from the cache. No `path`, no vendoring, no `[patch]`.
const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
\n\
[dependencies]\n\
macro-one = \"1.0\"\n";

/// The consumer's source: it invokes the registry macro, so the consumer's
/// compile reaches through the `--extern macro_one=<host dylib>` the driver
/// injects — the compile-or-fail proof the acceptance rides.
const APP_LIB: &str = "\
pub fn the_macro_value() -> u32 {\n\
    macro_one::value_of!()\n\
}\n";

/// The hand-written lock: `app` (checkout-local, no source) depends on
/// `macro-one` (the registry row). The engine parses the lock by content —
/// the same parse cargo's own output rides; a hand-written lock is valid
/// input to that parse, and cargo is never invoked (the fixture cache has
/// no index for a crate that exists only there).
const LOCK: &str = "\
# This file is automatically @generated by Cargo.\n\
# It is not intended for manual editing.\n\
version = 4\n\
\n\
[[package]]\n\
name = \"app\"\n\
version = \"0.1.0\"\n\
dependencies = [\n\
 \"macro-one\",\n\
]\n\
\n\
[[package]]\n\
name = \"macro-one\"\n\
version = \"1.0.0\"\n\
source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9regpm-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The fixture's three surfaces:
///
/// * `dir` — the checkout: the workspace root, the `app` member, the
///   hand-written lock;
/// * `cache_home` — the fixture `CARGO_HOME`: a registry cache layout with
///   the extracted `macro-one-1.0.0` tree (`registry/src/index.crates.io…/`),
///   the layout `registry_cache_sources` walks and `decide_registry_source`
///   pins;
/// * the child process wiring — `smelt build` runs with its working
///   directory at the checkout and `CARGO_HOME` at the fixture cache, so the
///   resolution is the real W36/W44 edge over the fixture's bytes.
///
/// Returns `(dir, cache_home)`. `macro_lib` selects the macro source so the
/// checkout-local test can drive the manifest-reading variant without a
/// second fixture writer.
fn write_fixture(dir: &Path, macro_lib: &str) -> (PathBuf, PathBuf) {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), APP_MANIFEST).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    fs::write(dir.join("Cargo.lock"), LOCK).unwrap();
    // The registry cache half: one index hash dir, one extracted tree. The
    // hash spells the crates.io index the real cache uses; the tree is what
    // `registry_cache_sources` finds behind the `macro-one-` prefix.
    let cache_home = dir.join("cargo-home");
    let tree = cache_home.join("registry/src/index.crates.io-1949cf8c6b5b557f/macro-one-1.0.0");
    fs::create_dir_all(tree.join("src")).unwrap();
    fs::write(tree.join("Cargo.toml"), MACRO_MANIFEST).unwrap();
    fs::write(tree.join("src/lib.rs"), macro_lib).unwrap();
    (dir.to_path_buf(), cache_home)
}

/// Drive the REAL binary: `smelt build --no-plugin --json` as a spawned
/// child at `dir`, with `CARGO_HOME` pinned to the fixture cache and the
/// driver binary pinned beside the binary (no plugin attempt — the stock
/// host path is the seam under test). Returns the parsed JSON object; a
/// non-zero exit fails with the child's stdout/stderr quoted.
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

/// Restore the test process's previous `CARGO_HOME` (the fixture caches are
/// set per build call above; the process-wide value must not leak past the
/// leg).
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

/// The host dylib the W34 path compiles the registry macro to (the
/// version-suffixed name the W42 keying keeps collision-free).
fn host_dylib(dir: &Path) -> PathBuf {
    dir.join(format!(
        "target/smelt/proc-macro-host/libmacro_one-1.0.0{}",
        std::env::consts::DLL_SUFFIX
    ))
}

/// The in-process request the checkout-local leg drives (the m7
/// precedent's own flow): the driver binary pinned beside the `smelt`
/// binary (no plugin attempt), two workers, the stock dev profile.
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

/// The proc-macro prior ledger the build stored for the fixture's macro
/// crate: the recorded source key, dylib key, and reads the next build's
/// reuse decision (and every planted control below) keys on.
fn prior_of(dir: &Path) -> ProcMacroPrior {
    let records_path = dir.join("target/smelt/records.cas");
    let records = FileStore::open(&records_path).expect("the records store opens");
    let key = proc_macro_prior_key("macro-one", "1.0.0");
    let (tag, bytes) = records
        .get(&key)
        .expect("the records store reads")
        .expect("the build stored the proc-macro prior");
    let (kind, _) = smelt_cas::Tag::unpack(tag).expect("the tag unpacks");
    assert_eq!(
        kind,
        smelt_cas::Tag::Manifest,
        "the prior is a manifest record"
    );
    ProcMacroPrior::decode(&bytes).expect("the prior decodes")
}

/// The acceptance's cold half: the fixture closure with a registry proc-
/// macro builds through the real binary, the macro's host dylib really
/// lands under the W34 path, and the consumer's compile-or-fail source
/// proves the `--extern` joined. The macro package itself compiles through
/// NO lib unit: it is excluded from the scheduler's slice — the host-dylib
/// pre-pass is its only route, so no phantom rlib exists beside the dylib.
#[test]
fn a_registry_proc_macro_closure_builds_cold_through_the_host_path() {
    let dir = scratch("cold");
    let (dir, cache) = write_fixture(&dir, MACRO_LIB);

    let report = build_json(&dir, &cache);
    // The macro's host dylib really landed: the W34 path compiled the
    // registry-sourced crate through a real worker.
    let dylib = host_dylib(&dir);
    assert!(
        dylib.is_file(),
        "the registry macro compiled to a host proc-macro dylib: {}",
        dylib.display()
    );
    // The consumer compiled against it: the compile-or-fail source invoked
    // the macro, so a build success means the `--extern` bound the dylib.
    let units = report
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units");
    let app = units
        .iter()
        .find(|unit| unit.get("name").and_then(JsonValue::as_str) == Some("app"))
        .expect("the consumer is a unit");
    assert!(
        app.get("rebuilt")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        "a fresh build rebuilds the consumer"
    );
    let rlib = app
        .get("rlib")
        .and_then(JsonValue::as_str)
        .expect("the unit names its rlib");
    assert!(
        Path::new(rlib).is_file(),
        "the consumer rlib landed: {rlib}"
    );
    // The macro package is NOT a scheduled unit: the pre-pass owns it.
    assert!(
        units
            .iter()
            .all(|unit| unit.get("package").and_then(JsonValue::as_str) != Some("macro-one")),
        "the registry macro compiles through the host path, never a phantom rlib unit"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The acceptance's warm half: the second build is a no-op — the sandbox
/// key holds, the dylib serves from the CAS (byte-identical restore), and
/// no unit rebuilds.
#[test]
fn the_second_build_is_a_noop_and_the_registry_dylib_is_reused() {
    let dir = scratch("noop");
    let (dir, cache) = write_fixture(&dir, MACRO_LIB);

    let first = build_json(&dir, &cache);
    let dylib = host_dylib(&dir);
    let cold_bytes = fs::read(&dylib).expect("the cold build left the dylib");
    assert!(
        first
            .get("already_built")
            .and_then(JsonValue::as_bool)
            .is_none_or(|built| !built),
        "the cold build is not a no-op"
    );

    let second = build_json(&dir, &cache);
    assert!(
        second
            .get("already_built")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        "the warm build is a no-op"
    );
    let units = second
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units");
    assert!(
        units.iter().all(|unit| !unit
            .get("rebuilt")
            .and_then(JsonValue::as_bool)
            .unwrap_or(true)),
        "nothing rebuilds on the no-op path"
    );
    let warm_bytes = fs::read(&dylib).expect("the warm build restored the dylib");
    assert_eq!(
        cold_bytes, warm_bytes,
        "the reuse path serves the same dylib bytes (the CAS restore, not a re-compile)"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The acceptance's edit half: editing the macro body (the registry cache
/// tree's source — the content the resolution keyed) moves the source key,
/// re-compiles the dylib, and the consumer rebuilds against the fresh
/// expansion. The edited literal makes the rebuild observable in the dylib
/// bytes themselves.
#[test]
fn editing_the_registry_macro_body_rebuilds_the_consumer() {
    let dir = scratch("edit");
    let (dir, cache) = write_fixture(&dir, MACRO_LIB);

    let _ = build_json(&dir, &cache);
    let dylib = host_dylib(&dir);
    let cold_bytes = fs::read(&dylib).expect("the cold dylib");

    // Edit the macro body IN the registry cache tree — the resolved source
    // is the cache's bytes, exactly the surface a registry crate's content
    // keys ride (the W36 prefix convention; the fixture cache is the test's
    // own scratch, never the host's real cargo home).
    let edited = MACRO_LIB.replace("\"42u32\"", "\"77u32\"");
    assert_ne!(edited, MACRO_LIB, "the edit moved the literal");
    fs::write(
        cache.join("registry/src/index.crates.io-1949cf8c6b5b557f/macro-one-1.0.0/src/lib.rs"),
        edited,
    )
    .unwrap();

    let second = build_json(&dir, &cache);
    let units = second
        .get("units")
        .and_then(JsonValue::as_array)
        .expect("units");
    let app = units
        .iter()
        .find(|unit| unit.get("name").and_then(JsonValue::as_str) == Some("app"))
        .expect("the consumer is a unit");
    assert!(
        app.get("rebuilt")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        "the consumer rebuilds against the fresh expansion"
    );
    let warm_bytes = fs::read(&dylib).expect("the re-compiled dylib");
    assert_ne!(
        cold_bytes, warm_bytes,
        "the macro-body edit re-compiled the dylib (the expansion moved)"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The checkout-local clause (§3.1, the W42 acceptance's third leg):
/// byte-identical checkouts of a manifest-reading macro derive distinct
/// expansion keys, while a plain macro stays content-only reusable. This
/// leg drives [`run_build`] in-process (the m7 precedent's own flow): the
/// two checkouts' worker sessions then share the test process's working
/// directory, so a plain macro's dylib bytes are identical across the roots
/// and the content-only formula's equality is observable — a `smelt build`
/// child process compiles with its working directory AT the workspace root,
/// and the dylib's debug info carries that directory (the DWARF `comp_dir`
/// the rustc invocation embeds), which would make even a plain macro's
/// bytes differ per root for a reason the expansion keying never names.
/// The registry resolution reads `CARGO_HOME` at build time; the fixture
/// cache is set per call and restored.
///
/// The keys recompute from the REAL ledgers the two builds wrote — the
/// recorded reads and the checkout identity are the driver's own inputs,
/// and the manifest read's presence in the ledger is asserted first, so the
/// classification input is observed, never assumed.
#[test]
fn a_manifest_reading_registry_macro_keys_checkout_local_a_plain_macro_stays_content_only() {
    // SAFETY: this test binary's other acceptance tests drive the `smelt`
    // binary as children and every child pins its own `CARGO_HOME`
    // explicitly (`build_json`'s `.env`), so the process-wide value set
    // here can only be observed by this thread's own `run_build` calls.
    // The previous value is restored when the leg ends.
    let previous_home = std::env::var_os("CARGO_HOME");
    let set_cache = |cache: &Path| unsafe { std::env::set_var("CARGO_HOME", cache) };

    // The manifest-reading macro, byte-identical, in two checkouts (and two
    // byte-identical cache homes — the checkout identity is the workspace
    // root, so the caches must be identical bytes for the clause to bite).
    let dir_a = scratch("manifest-a");
    let dir_b = scratch("manifest-b");
    let (dir_a, cache_a) = write_fixture(&dir_a, MANIFEST_READING_MACRO_LIB);
    let (dir_b, cache_b) = write_fixture(&dir_b, MANIFEST_READING_MACRO_LIB);

    set_cache(&cache_a);
    run_build(&request(&dir_a)).expect("checkout a's first build succeeds");
    set_cache(&cache_b);
    run_build(&request(&dir_b)).expect("checkout b's first build succeeds");
    restore_home(previous_home.clone());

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
    assert_eq!(
        prior_a.reads.key(),
        prior_b.reads.key(),
        "byte-identical checkouts carry the same recorded reads"
    );

    // The clause: the expansion key folds the checkout identity exactly when
    // the ledger carries the manifest read — two checkouts derive distinct
    // keys for byte-identical content.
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

    // The clause's control half: the plain macro (no manifest read) keys
    // content-only — the same bytes in two checkouts derive ONE key.
    let plain_a = scratch("plain-a");
    let plain_b = scratch("plain-b");
    let (plain_a, plain_cache_a) = write_fixture(&plain_a, MACRO_LIB);
    let (plain_b, plain_cache_b) = write_fixture(&plain_b, MACRO_LIB);
    set_cache(&plain_cache_a);
    run_build(&request(&plain_a)).expect("plain a builds");
    set_cache(&plain_cache_b);
    run_build(&request(&plain_b)).expect("plain b builds");
    restore_home(previous_home.clone());
    let plain_prior_a = prior_of(&plain_a);
    let plain_prior_b = prior_of(&plain_b);
    assert!(
        !plain_prior_a
            .reads
            .group(Group::Source)
            .contains(&manifest_key),
        "a plain macro records no manifest read"
    );
    if cfg!(target_os = "macos") {
        // A Mach-O link stamps a random LC_UUID and the output path as the
        // dylib's install name, so two links of identical input differ in
        // bytes on macOS; the source identity is what stays content-only.
        assert_eq!(plain_prior_a.source, plain_prior_b.source);
    } else {
        assert_eq!(
            plain_prior_a.dylib, plain_prior_b.dylib,
            "in-process compiles of identical input emit identical dylib bytes"
        );
    }
    let plain_key_a = smelt_cas::sandbox_key(
        &plain_prior_a.dylib,
        &plain_prior_a.source,
        &plain_prior_a.reads,
        None,
    );
    let plain_key_b = smelt_cas::sandbox_key(
        &plain_prior_b.dylib,
        &plain_prior_b.source,
        &plain_prior_b.reads,
        None,
    );
    if cfg!(target_os = "macos") {
        // Mach-O embeds a per-link LC_UUID and the absolute install name,
        // so the dylib bytes (and the key folding them) differ across
        // checkouts on macOS; the source identity stays content-only.
        let _ = (plain_key_a, plain_key_b);
        assert_eq!(plain_prior_a.source, plain_prior_b.source);
    } else {
        assert_eq!(
            plain_key_a, plain_key_b,
            "a plain macro's expansion stays content-only reusable across checkouts"
        );
    }

    for dir in [dir_a, dir_b, plain_a, plain_b] {
        fs::remove_dir_all(dir).unwrap();
    }
}

/// The planted control (§3.7): dropping a macro read from the key fires the
/// stale-expansion detector. The build's REAL ledger is the served ground
/// truth; the planted key amputates one recorded read (the manifest read —
/// exactly the read a key that forgets the macro's I/O would miss). The
/// `drive_sandbox` oracle refuses the amputated key with
/// [`SandboxViolation::MissedRead`] — a served read the recorded key never
/// carried (§3.6 INV-01: a key that misses an input is a bug).
#[test]
fn dropping_a_macro_read_from_the_key_fires_the_stale_expansion_detector() {
    let dir = scratch("planted");
    let (dir, cache) = write_fixture(&dir, MANIFEST_READING_MACRO_LIB);
    let _ = build_json(&dir, &cache);

    // The real ledger the build wrote — the served ground truth.
    let prior = prior_of(&dir);
    let manifest_key = Key::of(MACRO_MANIFEST.as_bytes());
    assert!(
        prior.reads.group(Group::Source).contains(&manifest_key),
        "the manifest read is in the served ledger"
    );

    // The planted key: the same expansion, one read dropped — the shape a
    // keying that forgets the macro's manifest I/O leaves behind.
    let mut recorded = ReadList::new();
    for group in Group::ALL {
        for key in prior.reads.group(group) {
            if *key != manifest_key {
                recorded.push(group, *key);
            }
        }
    }
    assert_ne!(recorded.key(), prior.reads.key(), "the plant moved the key");
    let op = SandboxOp {
        macro_dylib: prior.dylib,
        input: prior.source,
        recorded: recorded.clone(),
        loads_manifest_reader: false,
        checkout: checkout_key(&dir).expect("the checkout identity derives"),
        content_only: false,
        backend_failed: false,
        unit: 0,
    };
    let report = drive_sandbox(&op, &prior.reads, None);
    assert!(
        report.violations.contains(&SandboxViolation::MissedRead),
        "the amputated key is refused: the ledger carries a read the key forgot: {:?}",
        report.violations
    );

    // The control half: the honest key — the ledger as the build actually
    // recorded it — is clean.
    let honest_op = SandboxOp {
        macro_dylib: prior.dylib,
        input: prior.source,
        recorded: prior.reads.clone(),
        loads_manifest_reader: true,
        checkout: checkout_key(&dir).expect("the checkout identity derives"),
        content_only: false,
        backend_failed: false,
        unit: 0,
    };
    let honest_report = drive_sandbox(&honest_op, &prior.reads, None);
    assert!(
        honest_report.violations.is_empty(),
        "the honest recorded key is clean: {:?}",
        honest_report.violations
    );

    fs::remove_dir_all(&dir).unwrap();
}
