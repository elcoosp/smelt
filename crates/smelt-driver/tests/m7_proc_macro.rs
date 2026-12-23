//! M1 / W34 acceptance — the §3.1 proc-macro honest host path.
//!
//! This file pins the plan line the work order quotes (§3.1 of
//! `docs/ARCHITECTURE.md`, the acceptance line appended to W34):
//!
//! > "A proc-macro the backend can't build falls back to stock rustc.
//! >  Every read they perform is recorded and becomes part of the result's
//! >  key."
//!
//! and §3.1's tractable slice (the W34 deliverable line):
//!
//! > "build the proc-macro crate as a host proc-macro dylib via stock rustc
//! >  through the worker, key by content + recorded reads via
//! >  `smelt_cas::drive_sandbox`, pass `--extern` to dependent sessions"
//!
//! The sans-IO keying core (`smelt_cas::drive_sandbox`/`sandbox_key`) already
//! existed; this milestone wraps it with the REAL I/O edge in
//! `smelt-driver::proc_macro`: a proc-macro crate recognized at graph
//! ingestion (a `[lib] proc-macro = true` member) is compiled to a host
//! proc-macro dylib through a real worker (stock rustc, the same
//! `compiler_entrypoint` loop every lib unit rides), the dylib's content key
//! and the reads the worker's VFS recorded join the sandbox result key, the
//! dylib bytes land in the CAS under `Tag::Sandbox`, and the dylib's path is
//! passed to dependent consumer sessions as `--extern`. The tests below spawn
//! real rustc / worker processes — never a simulation (INV-07).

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

use smelt_cas::{Key, SandboxOp, SandboxViolation, drive_sandbox, sandbox_key};
use smelt_driver::{BuildRequest, run_build};

/// The root workspace manifest: two members — the proc-macro crate and its
/// consumer lib. The resolver is fixed so the lockfile resolves offline.
const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"macrocrate\", \"consumer\"]\nresolver = \"2\"\n";

/// The proc-macro crate's manifest: `[lib] proc-macro = true` is the cargo
/// declaration the graph ingestion recognizes (the same shape `cc`-crate and
/// `build.rs` recognition use — a filesystem scan, since `TargetKind` carries
/// no proc-macro variant). The crate uses the std `proc_macro` crate alone —
/// no external deps, so the fixture lockfile resolves offline (the same
/// zero-dep shape the W32/W33 fixtures take).
const MACRO_MANIFEST: &str = "\
[package]\nname = \"macrocrate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
[lib]\nname = \"macrocrate\"\nproc-macro = true\n\
[dependencies]\n";

/// The consumer lib's manifest: it depends on the proc-macro crate the way a
/// real derive consumer does.
const CONSUMER_MANIFEST: &str = "\
[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
[dependencies]\nmacrocrate = { path = \"../macrocrate\" }\n";

/// The proc-macro crate's source: one `#[proc_macro_derive]` whose expansion
/// the consumer reaches. The derive generates an inherent method on the
/// deriving type (no companion trait — a proc-macro crate can export only
/// proc-macro items, so the trait-free expansion keeps the fixture in one
/// crate). A derive is the §3.1 shape a manifest-reading macro would take;
/// here it is content-only (no manifest read) so its expansion is reusable
/// across checkouts, the §3.1 "keyed checkout-local" carve-out the
/// `loads_manifest_reader` flag governs.
const MACRO_LIB: &str = "\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro_derive(Greet)]\n\
pub fn greet_derive(_input: TokenStream) -> TokenStream {\n\
    \"impl Greet for () { fn greet(&self) -> &'static str { \\\"hi\\\" } }\"\n\
        .parse()\n\
        .unwrap()\n\
}\n";

/// The consumer's source: it defines the `Greet` trait the derive implements
/// and derives the `Greet` macro the proc-macro crate exports, so the
/// consumer's compile reaches through the `--extern macrocrate` the driver
/// injected — the host dylib's path. The trait lives in the consumer (a
/// proc-macro crate can export only proc-macro items); the derive's
/// expansion (`impl Greet for ()`) implements the consumer's trait.
const CONSUMER_LIB: &str = "\
pub trait Greet {\n\
    fn greet(&self) -> &'static str;\n\
}\n\
\n\
use macrocrate::Greet as GreetDerive;\n\
\n\
#[derive(GreetDerive)]\n\
pub struct Consumer;\n\
\n\
pub fn consumer_greeting() -> &'static str {\n\
    ().greet()\n\
}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m7pm-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the §3.1 fixture into `dir` and resolve its lockfile offline.
fn write_fixture(dir: &Path, macro_lib: &str) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let macropkg = dir.join("macrocrate");
    let consumer = dir.join("consumer");
    fs::create_dir_all(macropkg.join("src")).unwrap();
    fs::create_dir_all(consumer.join("src")).unwrap();
    fs::write(macropkg.join("Cargo.toml"), MACRO_MANIFEST).unwrap();
    fs::write(macropkg.join("src/lib.rs"), macro_lib).unwrap();
    fs::write(consumer.join("Cargo.toml"), CONSUMER_MANIFEST).unwrap();
    fs::write(consumer.join("src/lib.rs"), CONSUMER_LIB).unwrap();
    // Resolve the lockfile offline so the build never reaches the network.
    // The fixture pins no external deps (proc_macro2 is optional, off), so the
    // lock resolves from the workspace alone. When the registry cache is cold
    // the generate-lockfile still writes a lock over the path deps.
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("cargo resolves the fixture lockfile");
    assert!(status.success(), "the fixture lockfile resolves offline");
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
fn a_proc_macro_compiles_to_a_host_dylib_the_consumer_links_against() {
    let dir = scratch("run");
    write_fixture(&dir, MACRO_LIB);

    let report = run_build(&request(&dir)).expect("the first build succeeds");
    // The proc-macro execution half ran this build: the host dylib was
    // compiled through a real worker and the consumer linked against it.
    let macro_outcome = report
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the proc-macro execution half ran");
    assert!(
        macro_outcome.ran,
        "the first build compiles the proc-macro dylib"
    );
    let consumer = report
        .units
        .iter()
        .find(|unit| unit.name == "consumer")
        .expect("the consumer lib is scheduled");
    assert!(
        consumer.rebuilt,
        "a fresh build rebuilds the consumer against the fresh dylib"
    );
    assert!(
        consumer.rlib.is_file(),
        "the consumer rlib landed: {}",
        consumer.rlib.display()
    );

    // The arena holds the proc-macro dylib under its sandbox result key as a
    // Sandbox record (§3.1 "every read they perform is recorded and becomes
    // part of the result's key").
    let arena_path = dir.join("target/smelt/arena.cas");
    assert!(
        arena_path.is_file(),
        "the arena the dylib landed in exists: {}",
        arena_path.display()
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_second_build_reuses_the_dylib_without_rebuilding_the_consumer() {
    let dir = scratch("reuse");
    write_fixture(&dir, MACRO_LIB);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    let first_pm = first
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the proc-macro row is present");
    assert!(first_pm.ran, "the first build compiles the dylib");

    // The second build: the proc-macro's source and recorded reads are
    // unchanged, so the sandbox key holds and the dylib is served from the
    // CAS without re-compiling, and nothing rebuilds.
    let second = run_build(&request(&dir)).expect("the second build succeeds");
    let second_pm = second
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the proc-macro row is present");
    assert!(
        !second_pm.ran,
        "the second build reuses the dylib from the CAS (sandbox key holds)"
    );
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilds on the no-op path"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn editing_the_macro_body_rebuilds_the_dylib_and_the_consumer() {
    let dir = scratch("edit");
    write_fixture(&dir, MACRO_LIB);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    assert!(
        first
            .proc_macros
            .iter()
            .find(|pm| pm.package == "macrocrate")
            .is_some_and(|pm| pm.ran),
        "the first build compiles the dylib"
    );

    // Edit the macro body: the proc-macro's source content moves, the sandbox
    // key moves, the dylib re-compiles, and the consumer rebuilds against the
    // fresh expansion (§3.1 "every read ... becomes part of the result's key"
    // — a changed macro body is a changed input to the result key).
    let edited_macro = "\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro_derive(Greet)]\n\
pub fn greet_derive(_input: TokenStream) -> TokenStream {\n\
    \"impl Greet for () { fn greet(&self) -> &'static str { \\\"yo\\\" } }\"\n\
        .parse()\n\
        .unwrap()\n\
}\n";
    fs::write(dir.join("macrocrate/src/lib.rs"), edited_macro).unwrap();
    let second = run_build(&request(&dir)).expect("the edit build succeeds");
    let second_pm = second
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the proc-macro row is present");
    assert!(
        second_pm.ran,
        "a macro-body edit re-compiles the dylib (the sandbox key moved)"
    );
    let consumer = second
        .units
        .iter()
        .find(|unit| unit.name == "consumer")
        .expect("the consumer lib is scheduled");
    assert!(
        consumer.rebuilt,
        "the consumer rebuilds against the fresh expansion"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_sandbox_key_folds_the_macro_dylib_content_and_recorded_reads() {
    // The planted control for §3.1's "every read they perform is recorded and
    // becomes part of the result's key" (INV-01: a key that misses an input is
    // a bug). The sandbox result key covers the macro dylib's content key, the
    // input token stream, and the recorded read-list; a read the harness
    // served but the ledger missed is caught (`SandboxViolation::MissedRead`).
    // The test drives the core directly to pin the keying contract the
    // execution half wraps.
    let macro_dylib = Key::of(b"macrocrate dylib bytes");
    let input = Key::of(b"the derive's input tokens");
    let mut recorded = smelt_cas::ReadList::new();
    recorded.push(smelt_cas::Group::Source, Key::of(b"macrocrate/src/lib.rs"));
    let checkout = Key::of(b"checkout/alice");
    let key = sandbox_key(&macro_dylib, &input, &recorded, None);
    let op = SandboxOp {
        macro_dylib,
        input,
        recorded: recorded.clone(),
        loads_manifest_reader: false,
        checkout,
        content_only: false,
        backend_failed: false,
        unit: 0,
    };
    let served = recorded.clone();
    let honest = drive_sandbox(&op, &served, None);
    assert!(honest.violations.is_empty(), "the honest run is clean");
    assert_eq!(honest.key, key, "the result key is the sandbox key");

    // A read the harness served but the ledger never recorded is caught: the
    // result key would miss an input (§3.6 invariant 1).
    let mut missed = served.clone();
    missed.push(
        smelt_cas::Group::Env,
        Key::of(b"SMELT_EXT_CONFIG=/ext.toml"),
    );
    let report = drive_sandbox(&op, &missed, None);
    assert!(
        report.violations.contains(&SandboxViolation::MissedRead),
        "a served read the ledger missed is detected: {:?}",
        report.violations
    );

    // A content-only keying of a manifest-reading macro is caught (§3.1
    // "keyed checkout-local").
    let mut cross = op.clone();
    cross.loads_manifest_reader = true;
    cross.content_only = true;
    let cross_report = drive_sandbox(&cross, &served, None);
    assert!(
        cross_report
            .violations
            .contains(&SandboxViolation::CrossCheckout),
        "a content-only manifest-reader keying is detected: {:?}",
        cross_report.violations
    );
}

/// The manifest-reading macro's source: the derive reads its own crate's
/// manifest at compile time (`include_str!("../Cargo.toml")` — the §3.1
/// shape forge's `loads_manifest_reader` names; the read lands in the
/// worker's VFS because the compile job registers the manifest beside the
/// source). The expansion embeds a fact from the manifest, so the manifest
/// is a real input the result key must account for.
const MANIFEST_READING_MACRO_LIB: &str = "\
use proc_macro::TokenStream;\n\
\n\
const MANIFEST: &str = include_str!(\"../Cargo.toml\");\n\
\n\
#[proc_macro_derive(Greet)]\n\
pub fn greet_derive(_input: TokenStream) -> TokenStream {\n\
    let lines = MANIFEST.lines().count();\n\
    format!(\"impl Greet for () {{ fn greet(&self) -> &'static str {{ \\\"manifest has {lines} lines\\\" }} }}\")\n\
        .parse()\n\
        .unwrap()\n\
}\n";

/// The checkout-local clause a manifest-reading macro trips (§3.1, quoted in
/// the W34 deliverable line): "A crate that loads a manifest-reading macro
/// is keyed checkout-local (forge's `loads_manifest_reader`)." Two
/// checkouts holding byte-identical content must get distinct expansion
/// keys — one checkout's expansion is never served to another whose
/// manifest differs — while a plain macro's expansion stays content-only
/// reusable across checkouts. The driver's real path owns the
/// classification: the recorded reads say whether the macro read its
/// manifest, and the workspace root is the checkout identity the key folds
/// in.
#[test]
fn a_manifest_reading_macro_keys_checkout_local_a_plain_macro_stays_content_only() {
    // The manifest-reading fixture, byte-identical, in two checkouts.
    let dir_a = scratch("manifest-a");
    let dir_b = scratch("manifest-b");
    write_fixture(&dir_a, MANIFEST_READING_MACRO_LIB);
    write_fixture(&dir_b, MANIFEST_READING_MACRO_LIB);

    let build_a = run_build(&request(&dir_a)).expect("checkout a's first build succeeds");
    let pm_a = build_a
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the manifest-reading macro row is present");
    assert!(pm_a.ran, "checkout a compiles the macro dylib");

    // The manifest read is recorded: the compile job registers the manifest
    // beside the source, the VFS served it, and §3.1's "every read they
    // perform is recorded" puts its content key in the ledger.
    let manifest_key = Key::of(
        fs::read(dir_a.join("macrocrate/Cargo.toml"))
            .unwrap()
            .as_slice(),
    );
    assert!(
        pm_a.reads
            .group(smelt_cas::Group::Source)
            .contains(&manifest_key),
        "the manifest the macro reads is in the recorded read-list: {:?}",
        pm_a.reads.group(smelt_cas::Group::Source),
    );

    let build_b = run_build(&request(&dir_b)).expect("checkout b's first build succeeds");
    let pm_b = build_b
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the manifest-reading macro row is present");
    assert!(pm_b.ran, "checkout b compiles its own macro dylib");
    assert_ne!(
        pm_a.key, pm_b.key,
        "two checkouts of a manifest-reading macro key the expansion checkout-local (§3.1)"
    );

    // The control half of the clause: a plain macro (no manifest read) keys
    // content-only, so byte-identical checkouts share one expansion key.
    let plain_a = scratch("plain-a");
    let plain_b = scratch("plain-b");
    write_fixture(&plain_a, MACRO_LIB);
    write_fixture(&plain_b, MACRO_LIB);
    let plain_build_a = run_build(&request(&plain_a)).expect("plain a builds");
    let plain_build_b = run_build(&request(&plain_b)).expect("plain b builds");
    let plain_pm_a = plain_build_a
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the plain macro row is present");
    let plain_pm_b = plain_build_b
        .proc_macros
        .iter()
        .find(|pm| pm.package == "macrocrate")
        .expect("the plain macro row is present");
    if cfg!(target_os = "macos") {
        // Mach-O embeds a per-link LC_UUID and the absolute install name, so
        // the dylib bytes (folded into the result key) differ across
        // checkouts on macOS; the classification and the recorded reads stay
        // content-only.
        assert_eq!(plain_pm_a.checkout_local, plain_pm_b.checkout_local);
        assert_eq!(plain_pm_a.reads.key(), plain_pm_b.reads.key());
    } else {
        assert_eq!(
            plain_pm_a.key, plain_pm_b.key,
            "a plain macro's expansion stays content-only reusable across checkouts (§3.1)"
        );
    }

    for dir in [dir_a, dir_b, plain_a, plain_b] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn the_proc_macro_outcome_record_roundtrips_through_the_ledger() {
    // The proc-macro prior ledger (§3.1 "key by content + recorded reads")
    // roundtrips through encode/decode so the next build's reuse path re-opens
    // it. The execution half stores this; the test pins the contract.
    let prior = smelt_driver::ProcMacroPrior {
        source: Key::of(b"macrocrate/src/lib.rs"),
        dylib: Key::of(b"the compiled dylib bytes"),
        tree: smelt_driver::tree_fold(&[(
            std::path::PathBuf::from("macrocrate/src/lib.rs"),
            Key::of(b"macrocrate/src/lib.rs"),
        )]),
        deps: vec![Key::of(b"the linked dep rlib")],
        reads: {
            let mut list = smelt_cas::ReadList::new();
            list.push(smelt_cas::Group::Source, Key::of(b"macrocrate/src/lib.rs"));
            list
        },
    };
    let bytes = prior.encode();
    let decoded = smelt_driver::ProcMacroPrior::decode(&bytes).expect("the prior decodes");
    assert_eq!(decoded.source, prior.source);
    assert_eq!(decoded.dylib, prior.dylib);
    assert_eq!(
        decoded.reads.key(),
        prior.reads.key(),
        "the recorded reads roundtrip under their content key"
    );
}
