//! M2 acceptance — the pre-pass multi-version disambiguation, the plan's
//! third-named residual, quoted from `docs/STATUS.md` (the W50-completion
//! row's queue, carried from the W47/W48 rows' named-residual lists and
//! `docs/ARCHITECTURE.md` §5):
//!
//! > "a macro-dep closure carrying two versions of one package compiles
//! >  each version through its own job (the W41 disambiguation is not
//! >  extended into the pre-pass)" — W47's named residual.
//!
//! > "the pre-pass carries no multi-version disambiguation (two versions
//! >  of one dep in one macro's closure)" — W48's named residual.
//!
//! The engine defect the acceptance pins: the pre-pass's closure member
//! jobs (`proc_macro.rs::compile_dep_rlib`) carry no `-C metadata`
//! disambiguator — the W41 rule the MAIN path's units ride
//! (`sched.rs::disambiguation_args`, the per-unit `-C metadata` +
//! `-C extra-filename` over (package, version, features)) — so two
//! versions of one crate name in ONE macro closure compile two rlibs whose
//! `StableCrateIds` collide, and the macro session that loads BOTH (its own
//! `--extern` binding to one version, a closure member's metadata walk to
//! the other) hard-errors the build.
//!
//! The real seam: the `smelt` binary's pre-pass spawning real worker rustc
//! jobs. The fixture carries a checkout-local `[lib] proc-macro = true`
//! member whose manifest declares `dep-a 1.0.0` (which itself declares
//! `shared 1.0.0`) AND `shared 2.0.0` — two versions of one package in one
//! closure. The macro's expansion value pins BOTH bindings in one session:
//! `dep_a::A` = shared-1.0.0's stamp (baked into dep-a's metadata by ITS
//! compile) + `shared::STAMP` = the macro's own direct binding to 2.0.0.
//! A closure that aliases the versions (or a session that bound the macro
//! to 1.0.0) computes a different value and fails the consumer's const
//! proof, never silently.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_cas::{FileStore, Store};
use smelt_driver::{
    BuildRequest, MacroDepPrior, ProcMacroPrior, macro_dep_prior_key, proc_macro_prior_key,
    run_build,
};

/// The `shared` leaf's manifest: a plain registry lib, edition 2018.
const SHARED_ONE_MANIFEST: &str =
    "[package]\nname = \"shared\"\nversion = \"1.0.0\"\nedition = \"2018\"\n";

const SHARED_ONE_LIB: &str = "pub const STAMP: u32 = 100;\n";

/// The second `shared` version: the same crate name, an incompatible
/// stamp — the value proofs pin which version each session bound.
const SHARED_TWO_MANIFEST: &str =
    "[package]\nname = \"shared\"\nversion = \"2.0.0\"\nedition = \"2018\"\n";

const SHARED_TWO_LIB: &str = "pub const STAMP: u32 = 200;\n";

/// `dep-a`'s manifest: it declares the FIRST shared version.
const DEP_A_MANIFEST: &str = "\
[package]\nname = \"dep-a\"\nversion = \"1.0.0\"\nedition = \"2018\"\n\
\n\
[dependencies]\nshared = \"1.0.0\"\n";

/// `dep-a`'s lib: the constant bakes the FIRST shared version's stamp into
/// dep-a's own metadata — a dep-a compiled against the wrong version
/// carries a different value and fails the macro's proof.
const DEP_A_LIB: &str = "pub const A: u32 = shared::STAMP;\n";

/// The checkout-local macro's manifest: it declares `dep-a 1.0.0` AND the
/// SECOND shared version directly — two versions of one package in one
/// closure (the serde_derive-shape the residual names).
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
dep-a = \"1.0.0\"\n\
shared = \"2.0.0\"\n";

/// The macro crate's source: the expansion folds BOTH versions' facts —
/// `dep_a::A` (100, through dep-a's metadata) and `shared::STAMP` (200,
/// the macro's own direct `--extern` binding) plus the manifest's 10 lines
/// = 311. A session that bound the macro to 1.0.0 computes 210; a dep-a
/// compiled against 2.0.0 computes 410; an aliased closure cannot produce
/// both facts at all. The const proof pins the exact value.
const MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
const MANIFEST: &str = include_str!(\"../Cargo.toml\");\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    let value = dep_a::A + shared::STAMP + MANIFEST.lines().count() as u32;\n\
    format!(\"{value}u32\").parse().unwrap()\n\
}\n";

/// The consumer's manifest and proof: 311 = dep-a's shared-1 stamp (100) +
/// the macro's direct shared-2 stamp (200) + the manifest's 10 lines.
const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
\n\
[dependencies]\nmacro-one = { path = \"../macro-one\" }\n";

const APP_LIB: &str = "\
pub const THE_VALUE: u32 = macro_one::value_of!();\n\
\n\
const _VALUE_PROOF: [(); 311] = [(); THE_VALUE as usize];\n";

/// The hand-written lock: version-qualified dependency entries pin both
/// `shared` rows (the `resolve_lock` pin's exact string compare — the W41
/// fixture's spelling).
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
         ]\n\n\
         [[package]]\n\
         name = \"macro-one\"\n\
         version = \"0.1.0\"\n\
         dependencies = [\n\
         \"dep-a 1.0.0\",\n\
         \"shared 2.0.0\",\n\
         ]\n\n\
         [[package]]\n\
         name = \"dep-a\"\n\
         version = \"1.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         dependencies = [\n\
         \"shared 1.0.0\",\n\
         ]\n\n\
         [[package]]\n\
         name = \"shared\"\n\
         version = \"1.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n\
         [[package]]\n\
         name = \"shared\"\n\
         version = \"2.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9macmv-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the fixture checkout: the macro is a member, the three registry
/// trees sit in the fixture cache, the lock pins both shared versions.
/// Returns the cache path.
fn write_checkout(dir: &Path) -> PathBuf {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"macro-one\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    let mac = dir.join("macro-one");
    fs::create_dir_all(mac.join("src")).unwrap();
    fs::write(mac.join("Cargo.toml"), MACRO_MANIFEST).unwrap();
    fs::write(mac.join("src/lib.rs"), MACRO_LIB).unwrap();
    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), APP_MANIFEST).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    fs::write(dir.join("Cargo.lock"), lock()).unwrap();
    let cache_home = dir.join("cargo-home");
    let index = cache_home.join("registry/src/index.crates.io-1949cf8c6b5b557f");
    for (tree, manifest, lib) in [
        ("dep-a-1.0.0", DEP_A_MANIFEST, DEP_A_LIB),
        ("shared-1.0.0", SHARED_ONE_MANIFEST, SHARED_ONE_LIB),
        ("shared-2.0.0", SHARED_TWO_MANIFEST, SHARED_TWO_LIB),
    ] {
        let tree_dir = index.join(tree);
        fs::create_dir_all(tree_dir.join("src")).unwrap();
        fs::write(tree_dir.join("Cargo.toml"), manifest).unwrap();
        fs::write(tree_dir.join("src/lib.rs"), lib).unwrap();
    }
    cache_home
}

/// The in-process request (the `m9_macro_closure_dedup` precedent): the
/// driver binary pinned beside the `smelt` binary, two workers, the stock
/// dev profile.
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
/// `m9_checkout_macro_deps` precedent).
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
    let (_, bytes) = records
        .get(&key)
        .expect("the records store reads")
        .expect("the build stored the proc-macro prior");
    ProcMacroPrior::decode(&bytes).expect("the prior decodes")
}

/// The dep-closure prior ledger for one member.
fn dep_prior_of(dir: &Path, package: &str, version: &str) -> MacroDepPrior {
    let records =
        FileStore::open(&dir.join("target/smelt/records.cas")).expect("the records store opens");
    let key = macro_dep_prior_key(package, version);
    let (_, bytes) = records
        .get(&key)
        .expect("the records store reads")
        .expect("the build stored the dep-closure prior");
    MacroDepPrior::decode(&bytes).expect("the dep prior decodes")
}

/// The member rlib one closure version compiles to (the version-suffixed
/// name the W41/W42 keying keeps — two versions never alias one file).
fn member_rlib(dir: &Path, crate_name: &str, version: &str) -> PathBuf {
    dir.join("target/smelt/proc-macro-host/deps").join(format!(
        "lib{}-{}.rlib",
        crate_name.replace('-', "_"),
        version.replace('-', "_")
    ))
}

/// The core leg: a macro closure carrying TWO versions of one package
/// builds cold — each version compiles through its own real worker job,
/// the macro session loads BOTH (its direct `--extern` binding plus dep-a's
/// metadata walk), and the consumer's const proof pins that each session
/// bound its OWN version (dep-a's shared-1 stamp baked into its metadata,
/// the macro's direct shared-2 binding).
#[test]
fn a_macro_closure_carrying_two_versions_of_one_package_builds() {
    let dir = scratch("cold");
    let cache = write_checkout(&dir);

    let report = with_cache(&cache, || {
        run_build(&request(&dir))
            .unwrap_or_else(|error| panic!("the multi-version closure builds cold: {error}"))
    });
    let macro_row = report
        .proc_macros
        .iter()
        .find(|row| row.package == "macro-one")
        .expect("the macro row");
    assert!(
        macro_row.violations.is_empty(),
        "the honest drive is clean: {:?}",
        macro_row.violations
    );
    // Each version compiled through its own job, exactly once (the M1
    // ledger's dedup holds across the versions too).
    for (package, version) in [("shared", "1.0.0"), ("dep-a", "1.0.0"), ("shared", "2.0.0")] {
        let member = macro_row
            .closure
            .iter()
            .find(|member| member.package == package && member.version == version)
            .unwrap_or_else(|| panic!("the closure row carries {package} {version}"));
        assert!(
            member.ran && !member.hit,
            "the cold build compiled {package} {version} once: {member:?}"
        );
    }
    // Both rlibs landed — the version-suffixed names never alias.
    for (name, version) in [("shared", "1.0.0"), ("shared", "2.0.0")] {
        assert!(
            member_rlib(&dir, name, version).is_file(),
            "{name} {version} compiled to its own rlib"
        );
    }
    assert_ne!(
        fs::read(member_rlib(&dir, "shared", "1.0.0")).expect("the rlib reads"),
        fs::read(member_rlib(&dir, "shared", "2.0.0")).expect("the rlib reads"),
        "the two versions carry distinct bytes (distinct stamps)"
    );
    assert!(
        report.units.iter().any(|unit| unit.package == "app"),
        "the consumer compiled — the const proof pinned 311"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The warm half: the multi-version closure serves from the ledger without
/// a spawn, nothing rebuilds, and the priors carry each version's OWN
/// identity (two versions of one package never alias one prior slot — the
/// W41/W42 keying).
#[test]
fn the_warm_build_noops_over_the_multi_version_closure() {
    let dir = scratch("warm");
    let cache = write_checkout(&dir);

    with_cache(&cache, || {
        run_build(&request(&dir)).expect("the cold build")
    });
    let cold_one = fs::read(member_rlib(&dir, "shared", "1.0.0")).expect("the cold rlib reads");
    let cold_two = fs::read(member_rlib(&dir, "shared", "2.0.0")).expect("the cold rlib reads");

    let report = with_cache(&cache, || {
        run_build(&request(&dir)).expect("the warm build")
    });
    assert!(
        report.units.iter().all(|unit| !unit.rebuilt),
        "the warm build rebuilt nothing"
    );
    let macro_row = report
        .proc_macros
        .iter()
        .find(|row| row.package == "macro-one")
        .expect("the macro row");
    assert!(macro_row.hit, "the macro dylib served from the CAS");
    for member in &macro_row.closure {
        assert!(
            !member.ran && member.hit,
            "the closure member {} {} served from the ledger: {member:?}",
            member.package,
            member.version
        );
    }
    assert_eq!(
        cold_one,
        fs::read(member_rlib(&dir, "shared", "1.0.0")).expect("the warm rlib reads"),
        "shared 1.0.0 served byte-identical"
    );
    assert_eq!(
        cold_two,
        fs::read(member_rlib(&dir, "shared", "2.0.0")).expect("the warm rlib reads"),
        "shared 2.0.0 served byte-identical"
    );
    // Two versions, two prior slots, two rlib keys — never one alias.
    let one = dep_prior_of(&dir, "shared", "1.0.0");
    let two = dep_prior_of(&dir, "shared", "2.0.0");
    assert_ne!(
        one.rlib, two.rlib,
        "each version's prior carries its own rlib key"
    );
    let macro_prior = macro_prior_of(&dir);
    assert_eq!(
        macro_prior.deps.len(),
        3,
        "the macro prior folds the whole multi-version closure"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// Planted control: a closure member compiled against the WRONG version of
/// the shared package is caught by the value proofs — dep-a's metadata
/// bakes its binding's stamp, so serving dep-a a 2.0.0-linked rlib (or the
/// macro a 1.0.0-bound dylib) moves the expansion value and fails the
/// consumer's const proof. Pinned here by re-keying dep-a's prior slot to
/// the WRONG version's identity: the ledger's reuse gate must refuse a
/// slot whose recorded identity is another member's, and the honest
/// re-compile restores the correct binding.
#[test]
fn a_member_prior_carrying_another_members_identity_refuses_and_recompiles() {
    let dir = scratch("control");
    let cache = write_checkout(&dir);

    with_cache(&cache, || {
        run_build(&request(&dir)).expect("the cold build")
    });
    let cold_one = fs::read(member_rlib(&dir, "shared", "1.0.0")).expect("the cold rlib reads");

    // Plant the bug: dep-a's prior slot now records the input identity of
    // the shared-2.0.0 member (a ledger that confused two versions). The
    // reuse gate compares the whole input identity — dep-a's own inputs
    // (its tree, its deps' rlib keys) differ from shared-2.0.0's — so the
    // gate must MISS and re-compile dep-a honestly, never serve a foreign
    // member's rlib under dep-a's name.
    let wrong = dep_prior_of(&dir, "shared", "2.0.0");
    let records_path = dir.join("target/smelt/records.cas");
    let mut records = FileStore::open(&records_path).expect("the records store opens");
    records
        .insert(
            macro_dep_prior_key("dep-a", "1.0.0"),
            smelt_cas::Tag::Manifest.pack(false),
            &wrong.encode(),
        )
        .expect("the planted prior stores");
    records.commit().expect("the planted prior commits");
    records.flush().expect("the planted prior flushes");

    let report = with_cache(&cache, || {
        run_build(&request(&dir))
            .unwrap_or_else(|error| panic!("the planted control re-compiles honestly: {error}"))
    });
    let macro_row = report
        .proc_macros
        .iter()
        .find(|row| row.package == "macro-one")
        .expect("the macro row");
    let dep_a = macro_row
        .closure
        .iter()
        .find(|member| member.package == "dep-a")
        .expect("the dep-a member row");
    assert!(
        dep_a.ran,
        "the confused prior missed the reuse gate and re-compiled dep-a: {dep_a:?}"
    );
    assert!(
        report
            .units
            .iter()
            .all(|unit| unit.package != "app" || !unit.rebuilt),
        "the honest re-compile reproduced the same binding: the consumer's proof still holds"
    );
    assert_eq!(
        cold_one,
        fs::read(member_rlib(&dir, "shared", "1.0.0")).expect("the warm rlib reads"),
        "the planted control moved nothing it should not"
    );

    fs::remove_dir_all(&dir).unwrap();
}
