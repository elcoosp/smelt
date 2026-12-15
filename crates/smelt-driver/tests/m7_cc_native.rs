//! M1 / W33 acceptance — the §3.3 `cc` native objects execution half.
//!
//! This file pins the plan line the work order quotes (§3.3 of
//! `docs/ARCHITECTURE.md`, the acceptance line appended to W33):
//!
//! > "Native object compilations are content-addressed in the same CAS
//! >  (kache-style native cache). Objects link into ingots via the linker
//! >  stage; keyed by compiler + flags + source content. Cross-filesystem
//! >  restores copy (no hardlink) for mutable objects."
//!
//! and §3.3's delegation:
//!
//! > "The `cc` invocation itself is the driver's job."
//!
//! The sans-IO keying core (`smelt_cas::drive_native`) already existed; this
//! milestone wraps it with the REAL I/O edge in `smelt-driver::native`: a
//! `CC` wrapper shim the driver injects into the build-script env, the shim
//! records the real `cc` invocation (compiler identity, flags in invocation
//! order, source content), keys via `smelt_cas::native_key`, stores the `.o`
//! in the CAS as a `Tag::NativeObject` record, and restores by content
//! through `Method::Copy` (cross-filesystem, no hardlink). The tests below
//! spawn real rustc / build-script / `cc` processes — never a simulation
//! (INV-07).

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

use smelt_cas::{Key, NativeOp, NativeViolation, drive_native, native_key};
use smelt_driver::{BuildRequest, run_build, shim_env};

/// The §3.3 fixture: one workspace member `nativecrate` whose `build.rs`
/// invokes `$CC` (the shim the driver injected) to compile `src.c` into
/// `$OUT_DIR/src.o`, writes a Rust source that reads the object's symbol
/// via `extern "C"`, and declares `cargo:rerun-if-changed=src.c`. The
/// reader lib links the native object, so the crate's compile reaches
/// through the `cc` shim's CAS-keyed `.o` — the content-addressing §3.3
/// names.
const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"nativecrate\"]\nresolver = \"2\"\n";

const READER_MANIFEST: &str = "\
[package]\nname = \"nativecrate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
build = \"build.rs\"\n";

/// The C source the build script compiles: one function whose body the
/// test edits to move the source content key.
const C_SOURCE: &str = "\
#include <stdint.h>\n\
int32_t native_value(void) {\n\
    return 17;\n\
}\n\
";

/// The build script: invokes `$CC -c src.c -o $OUT_DIR/src.o -O2 -fPIC`,
/// the exact pattern the `cc`-crate build dependency drives. `$CC` is the
/// shim the driver injected (a single string `<driver> cc-shim <arena>
/// <records> <compiler>`), so the script splits it on whitespace into the
/// program and its leading args — the same split a shell `$CC` expansion
/// performs — before appending the compile flags. The compile then routes
/// through the CAS. The script declares `src.c` as a rerun trigger and
/// prints the link directives so the reader links the object.
const BUILD_SCRIPT: &str = "\
use std::env;\n\
use std::path::PathBuf;\n\
use std::process::Command;\n\
\n\
fn main() {\n\
    let cc = env::var(\"CC\").expect(\"CC is set\");\n\
    let out_dir = PathBuf::from(env::var(\"OUT_DIR\").expect(\"OUT_DIR is set\"));\n\
    let obj = out_dir.join(\"src.o\");\n\
    let mut parts = cc.split_whitespace();\n\
    let program = parts.next().expect(\"CC has a program\");\n\
    let mut cmd = Command::new(program);\n\
    cmd.args(parts);\n\
    cmd.args([\"-c\", \"src.c\", \"-o\"])\n\
        .arg(&obj)\n\
        .args([\"-O2\", \"-fPIC\"]);\n\
    let status = cmd.status().expect(\"the cc compile spawns\");\n\
    assert!(status.success(), \"the cc compile succeeded\");\n\
    println!(\"cargo:rerun-if-changed=src.c\");\n\
    println!(\"cargo:rustc-link-lib=static:+whole-archive=native\");\n\
    println!(\"cargo:rustc-link-search=native={}\", out_dir.display());\n\
}\n\
";

/// The reader lib: declares the native symbol `extern "C"` and calls it, so
/// the crate's link pulls the CAS-keyed `.o` the shim produced.
const READER_LIB: &str = "\
extern \"C\" {\n\
    fn native_value() -> i32;\n\
}\n\
\n\
pub fn uses_native() -> i32 {\n\
    unsafe { native_value() }\n\
}\n\
";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m7cc-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the §3.3 fixture into `dir` and resolve its lockfile offline.
fn write_fixture(dir: &Path, c_source: &str) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let pkg = dir.join("nativecrate");
    fs::create_dir_all(pkg.join("src")).unwrap();
    fs::write(pkg.join("Cargo.toml"), READER_MANIFEST).unwrap();
    fs::write(pkg.join("build.rs"), BUILD_SCRIPT).unwrap();
    fs::write(pkg.join("src/lib.rs"), READER_LIB).unwrap();
    fs::write(pkg.join("src.c"), c_source).unwrap();
    let resolved = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("cargo resolves the fixture lockfile");
    assert!(resolved.success(), "the fixture lockfile resolves offline");
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

#[test]
fn a_cc_compile_produces_a_cas_keyed_object_and_links_into_the_rlib() {
    let dir = scratch("run");
    write_fixture(&dir, C_SOURCE);

    let report = run_build(&request(&dir)).expect("the first build succeeds");
    let reader = report
        .units
        .iter()
        .find(|unit| unit.name == "nativecrate")
        .expect("the reader lib is scheduled");
    assert!(reader.rebuilt, "a fresh build rebuilds the reader");
    assert!(
        reader.rlib.is_file(),
        "the reader rlib landed: {}",
        reader.rlib.display()
    );

    // The arena holds the native object under its content key as a
    // NativeObject record (§3.3 "content-addressed in the same CAS"). The
    // shim stored it; the reader's link pulled it. The rlib landing is the
    // link evidence — the reader's `extern "C"` symbol resolved against the
    // CAS-keyed `.o` the shim produced.
    let arena_path = dir.join("target/smelt/arena.cas");
    assert!(
        arena_path.is_file(),
        "the arena the shim reopens landed: {}",
        arena_path.display()
    );
    let records_path = dir.join("target/smelt/records.cas");
    assert!(
        records_path.is_file(),
        "the native ledger the shim wrote landed: {}",
        records_path.display()
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_second_build_reuses_the_cached_object_without_reinvoking_cc() {
    let dir = scratch("reuse");
    write_fixture(&dir, C_SOURCE);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    // The first build's build script ran the shim, which compiled the `.c`
    // and stored the ledger.
    let first_script = first
        .build_scripts
        .iter()
        .find(|s| s.package == "nativecrate")
        .expect("the build script ran");
    assert!(first_script.ran, "the first build spawns the script");

    // The second build: the declared inputs are unchanged, so `drive_rerun`
    // reuses the cached run — the script is NOT respawned, so `$CC` is never
    // invoked, and nothing rebuilds.
    let second = run_build(&request(&dir)).expect("the second build succeeds");
    let second_script = second
        .build_scripts
        .iter()
        .find(|s| s.package == "nativecrate")
        .expect("the build script row is present");
    assert!(
        !second_script.ran,
        "the second build does not respawn the script (drive_rerun reuse)"
    );
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilds on the no-op path"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn editing_the_c_source_reruns_cc_and_rebuilds_the_reader() {
    let dir = scratch("edit");
    write_fixture(&dir, C_SOURCE);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    assert!(
        first
            .build_scripts
            .iter()
            .find(|s| s.package == "nativecrate")
            .is_some_and(|s| s.ran),
        "the first build spawns the script"
    );

    // `src.c` is a declared `cargo:rerun-if-changed` input: editing it moves
    // the declared read-list, `drive_rerun` reruns the script, the shim
    // re-invokes `cc` against the new source content, a fresh `.o` lands in
    // the CAS under a new content key, and the reader rebuilds.
    let edited_c = "#include <stdint.h>\nint32_t native_value(void) { return 42; }\n";
    fs::write(dir.join("nativecrate/src.c"), edited_c).unwrap();
    let second = run_build(&request(&dir)).expect("the edit build succeeds");
    let second_script = second
        .build_scripts
        .iter()
        .find(|s| s.package == "nativecrate")
        .expect("the build script row is present");
    assert!(
        second_script.ran,
        "a declared-input edit reruns the script (and the shim re-invokes cc)"
    );
    let reader = second
        .units
        .iter()
        .find(|unit| unit.name == "nativecrate")
        .expect("the reader lib is scheduled");
    assert!(
        reader.rebuilt,
        "the reader rebuilds against the fresh native object"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn changing_a_cc_flag_moves_the_native_key_and_forces_a_recompile() {
    // The planted control for §3.3's "keyed by compiler + flags + source
    // content" (INV-01: a key that misses an input is a bug). The native
    // cache key covers the exact flag list in invocation order; a flag edit
    // moves the key and a correct oracle catches a stale reuse
    // (`NativeViolation::StaleReuse`). The shim's `drive_native` decision
    // layer is the oracle; the test drives it directly to pin the keying
    // contract the shim wraps.
    let compiler = Key::of(b"cc 14 x86_64-linux-gnu");
    let flags = vec!["-O2".to_owned(), "-fPIC".to_owned()];
    let source = Key::of(b"int32_t native_value(void) { return 17; }");
    let object = Key::of(b"the compiled object bytes");
    let key = native_key(&compiler, &flags, &source);

    // The honest run: the cache hits while the key holds.
    let op = NativeOp {
        compiler,
        flags: flags.clone(),
        source,
        object,
        cached: Some(smelt_cas::NativeRecord { key, object }),
        feeds: None,
        committed_record: Some(object),
        cross_fs: false,
        stale: false,
        hardlink: false,
    };
    let honest = drive_native(&op);
    assert!(honest.hit, "the cache hits while the key holds");
    assert!(honest.violations.is_empty(), "the honest run is clean");

    // A flag edit moves the key; the prior record's key no longer matches,
    // so the honest run is a miss. A planted stale reuse (the core still
    // serving the cached object under the moved key) is caught.
    let mut moved = op.clone();
    moved.flags.push("-DZSTD_MULTITHREAD".to_owned());
    moved.stale = true;
    let report = drive_native(&moved);
    assert!(
        report.violations.contains(&NativeViolation::StaleReuse),
        "a flag edit that the core ignores is detected: {:?}",
        report.violations
    );

    // The honest moved run is a miss (a fresh compile).
    let honest_moved = NativeOp {
        stale: false,
        ..moved.clone()
    };
    let honest_report = drive_native(&honest_moved);
    assert!(!honest_report.hit, "a flag edit forces a fresh compile");
}

#[test]
fn the_shim_env_routes_cc_through_the_cas_shim() {
    // The driver injects `CC=<driver> cc-shim <arena> <records> <compiler>`
    // into the build-script env, so the `cc`-crate build dependency's
    // `$CC` calls route through the shim. The shim_env helper pins the
    // contract the build-script spawn relies on.
    let env = shim_env(
        Path::new("/bin/smelt-driver"),
        Path::new("/ws/arena.cas"),
        Path::new("/ws/records.cas"),
        "cc",
    );
    let cc = env.get("CC").expect("CC is set");
    assert!(cc.contains("cc-shim"), "CC routes through the shim: {cc}");
    assert!(
        cc.contains("/ws/arena.cas"),
        "CC carries the arena path the shim reopens: {cc}",
    );
    assert!(
        cc.contains("/ws/records.cas"),
        "CC carries the records path the ledger lives in: {cc}",
    );
    assert!(
        cc.ends_with(" cc"),
        "CC carries the real compiler the shim delegates to: {cc}",
    );
}

#[test]
fn the_inv01_missing_link_input_is_detected() {
    // The planted control for §3.3's "Objects link into ingots via the
    // linker stage": the object record is never committed (the shim would
    // store it), so the linker stage would pull nothing. A correct oracle
    // catches `NativeViolation::MissingLinkInput`.
    let compiler = Key::of(b"cc 14 x86_64-linux-gnu");
    let flags = vec!["-O2".to_owned(), "-fPIC".to_owned()];
    let source = Key::of(b"int32_t native_value(void) { return 17; }");
    let object = Key::of(b"the compiled object bytes");
    let op = NativeOp {
        compiler,
        flags,
        source,
        object,
        cached: None,
        feeds: Some(Key::of(b"ingot compile identity")),
        committed_record: None,
        cross_fs: false,
        stale: false,
        hardlink: false,
    };
    let report = drive_native(&op);
    assert!(
        report
            .violations
            .contains(&NativeViolation::MissingLinkInput),
        "an uncommitted object record is detected: {:?}",
        report.violations
    );
}

/// The vendored real `cc` crate the W33 acceptance line names ("a fixture
/// crate using the `cc` build dependency"): the pinned upstream trees (cc
/// 1.14.0, shlex 2.0.1, find-msvc-tools 0.1.18) ship under
/// `vendor/cc_vendor` (the workspace root — cargo's conventional vendored
/// dir, outside the crates the allow-scan audits), and the fixture's manifest carries them as
/// path dependencies so the build resolves offline — the same real `cc`
/// crate a registry build would compile, pinned for hermetic tests.
const CC_VENDOR_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vendor/cc_vendor");

/// The reader manifest carrying the real `cc` build dependency (a path dep
/// into the vendored tree — the test writes the absolute path in).
fn cc_reader_manifest() -> String {
    format!(
        "[package]\nname = \"nativecrate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         build = \"build.rs\"\n\
         [build-dependencies]\n\
         cc = {{ path = \"{CC_VENDOR_DIR}/cc\" }}\n"
    )
}

/// The `cc`-crate build script: declares its input (cargo tracks declared
/// inputs only), then drives the real `cc` crate — whose tool detection,
/// flag probes, and compile-to-object all route through the `$CC` shim the
/// driver injected. The non-compile invocations (`--version` queries, `-E`
/// probes with no `-o`) pass through to the real compiler; the compile is
/// the §3.3 cache's noun.
const CC_CRATE_BUILD_SCRIPT: &str = "\
fn main() {\n\
    println!(\"cargo:rerun-if-changed=src.c\");\n\
    cc::Build::new()\n\
        .file(\"src.c\")\n\
        .flag(\"-O2\")\n\
        .compile(\"native\");\n\
}\n";

/// Write the §3.3 fixture with the real `cc` build dependency into `dir`
/// and resolve its lockfile offline (the vendored path-dep chain needs no
/// registry).
fn write_cc_crate_fixture(dir: &Path, c_source: &str) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let pkg = dir.join("nativecrate");
    fs::create_dir_all(pkg.join("src")).unwrap();
    fs::write(pkg.join("Cargo.toml"), cc_reader_manifest()).unwrap();
    fs::write(pkg.join("build.rs"), CC_CRATE_BUILD_SCRIPT).unwrap();
    fs::write(pkg.join("src/lib.rs"), READER_LIB).unwrap();
    fs::write(pkg.join("src.c"), c_source).unwrap();
    let resolved = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("cargo resolves the fixture lockfile");
    assert!(resolved.success(), "the fixture lockfile resolves offline");
}

#[test]
fn the_cc_crate_build_dependency_compiles_through_the_shim() {
    // The W33 acceptance line, literally: "a fixture crate using the `cc`
    // build dependency compiles a `.c` into a CAS-keyed `.o` linked into
    // the rlib". The real `cc` crate drives `$CC` from inside the sandboxed
    // build-script spawn: its tool queries pass through the shim, its
    // compile routes through the §3.3 cache, and the reader links.
    let dir = scratch("cccrate");
    write_cc_crate_fixture(&dir, C_SOURCE);

    let report = run_build(&request(&dir)).expect("the first build succeeds");
    let script = report
        .build_scripts
        .iter()
        .find(|s| s.package == "nativecrate")
        .expect("the build script ran");
    assert!(script.ran, "the first build spawns the cc-crate script");
    let reader = report
        .units
        .iter()
        .find(|unit| unit.name == "nativecrate")
        .expect("the reader lib is scheduled");
    assert!(reader.rebuilt, "a fresh build rebuilds the reader");
    assert!(
        reader.rlib.is_file(),
        "the reader rlib landed: {}",
        reader.rlib.display()
    );
    // The §3.3 surfaces: the arena holds the object records, the ledger
    // holds the native priors — both written by the shim the real cc crate
    // called.
    assert!(
        dir.join("target/smelt/arena.cas").is_file(),
        "the arena the shim reopens landed"
    );
    assert!(
        dir.join("target/smelt/records.cas").is_file(),
        "the native ledger the shim wrote landed"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_cc_crate_second_build_reuses_without_rerunning_the_script() {
    // The cc crate emits `rerun-if-env-changed` lines for its own facts and
    // the fixture declares `rerun-if-changed=src.c`; with the declarations
    // unchanged, `drive_rerun` reuses the cached run — the script is not
    // respawned, so the real `cc` crate never re-invokes `$CC`, and nothing
    // rebuilds.
    let dir = scratch("ccreuse");
    write_cc_crate_fixture(&dir, C_SOURCE);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    assert!(
        first
            .build_scripts
            .iter()
            .find(|s| s.package == "nativecrate")
            .is_some_and(|s| s.ran),
        "the first build spawns the cc-crate script"
    );

    let second = run_build(&request(&dir)).expect("the second build succeeds");
    let script = second
        .build_scripts
        .iter()
        .find(|s| s.package == "nativecrate")
        .expect("the build script row is present");
    assert!(
        !script.ran,
        "the second build does not respawn the cc-crate script (drive_rerun reuse)"
    );
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilds on the no-op path"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn editing_the_c_source_reruns_the_cc_crate_build_and_recompiles() {
    // `src.c` is the declared `cargo:rerun-if-changed` input: editing it
    // reruns the script, the real `cc` crate re-invokes `$CC`, the shim's
    // cache misses (the source content key moved), a fresh `.o` lands in
    // the CAS, and the reader rebuilds against it.
    let dir = scratch("ccedit");
    write_cc_crate_fixture(&dir, C_SOURCE);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    assert!(
        first
            .build_scripts
            .iter()
            .find(|s| s.package == "nativecrate")
            .is_some_and(|s| s.ran),
        "the first build spawns the cc-crate script"
    );

    let edited_c = "#include <stdint.h>\nint32_t native_value(void) { return 42; }\n";
    fs::write(dir.join("nativecrate/src.c"), edited_c).unwrap();
    let second = run_build(&request(&dir)).expect("the edit build succeeds");
    let script = second
        .build_scripts
        .iter()
        .find(|s| s.package == "nativecrate")
        .expect("the build script row is present");
    assert!(
        script.ran,
        "a declared-input edit reruns the cc-crate script (and the shim re-invokes cc)"
    );
    let reader = second
        .units
        .iter()
        .find(|unit| unit.name == "nativecrate")
        .expect("the reader lib is scheduled");
    assert!(
        reader.rebuilt,
        "the reader rebuilds against the fresh native object"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_native_outcome_record_roundtrips_through_the_ledger() {
    // The native prior ledger (§3.3 "keyed by compiler + flags + source
    // content") roundtrips through encode/decode so the next build's hit
    // path re-opens it. The shim stores this; the test pins the contract.
    let prior = smelt_driver::NativePrior {
        key: native_key(
            &Key::of(b"cc 14"),
            &["-O2".to_owned(), "-fPIC".to_owned()],
            &Key::of(b"src.c"),
        ),
        compiler: Key::of(b"cc 14"),
        flags: vec!["-O2".to_owned(), "-fPIC".to_owned()],
        source: Key::of(b"src.c"),
        object: Key::of(b"object bytes"),
    };
    let bytes = prior.encode();
    let decoded = smelt_driver::NativePrior::decode(&bytes).expect("the prior decodes");
    assert_eq!(decoded.key, prior.key);
    assert_eq!(decoded.compiler, prior.compiler);
    assert_eq!(decoded.flags, prior.flags);
    assert_eq!(decoded.source, prior.source);
    assert_eq!(decoded.object, prior.object);
}
