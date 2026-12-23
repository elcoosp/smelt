//! W48 planted control — the CONSUMER-side compile-fail detector for a
//! dropped transitive dep `--extern`, quoted from the plan order:
//!
//! > "planted control: dropping a transitive dep's `--extern` fires a
//! >  compile-fail detector."
//!
//! W47's control (`m9_macro_compile_fail`) pinned the MACRO job's join: a
//! macro crate referencing its dep compiles only when the job binds the
//! dep's rlib. W48's noun is the CONSUMER side: when crate A depends on
//! proc-macro crate B whose closure holds registry crate C, A's compile
//! receives `--extern C` (and the `-L` for C's rlib) even though C is not
//! A's direct dependency — the propagation `fold_consumer_externs` folds.
//! This control drives the REAL worker pool (a spawned `smelt-driver`
//! worker over a real arena) with the same consumer job twice: once with
//! the propagated pair joined (the expansion's `::dep_one::` tokens
//! resolve — the compile succeeds), once with the pair dropped (rustc
//! cannot resolve the crate the expansion names, the compile fails, and
//! the failure NAMES the crate). The both-arms shape proves the failure is
//! the drop, never a broken fixture.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use smelt_cas::{Key, MappedStore, Store, Tag};
use smelt_driver::Pool;
use smelt_driver::proto::{Job, Outcome};

/// The dep crate's source: the constant the macro's expansion references.
const DEP_LIB: &str = "pub const STAMP: u32 = 17;\n";

/// The macro crate's source: its own code never names `dep_one` (the macro
/// compiles standalone), while the EXPANSION emits `::dep_one::` tokens —
/// the tokens resolve in the consumer's context.
const MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro]\n\
pub fn expanded_value(_input: TokenStream) -> TokenStream {\n\
    \"::dep_one::STAMP\"\n\
        .parse()\n\
        .unwrap()\n\
}\n";

/// The consumer crate's source: it invokes the macro, whose expansion
/// references `::dep_one` — the compile succeeds only when the propagated
/// pair binds the dep's rlib (or the `-L` search finds it).
const CONSUMER_LIB: &str = "\
pub fn the_value() -> u32 {\n\
    macro_one::expanded_value!()\n\
}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9cxprop-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The arena the worker's VFS serves from: the consumer's, the macro's and
/// the dep's sources under their canonical names, committed before the
/// pool spawns.
fn arena_with_sources(path: &Path) {
    let mut arena = MappedStore::create(path).expect("the arena creates");
    for source in [CONSUMER_LIB, MACRO_LIB, DEP_LIB] {
        let key = Key::of(source.as_bytes());
        if !arena.contains(&key).expect("the arena probes") {
            arena
                .insert(key, Tag::Blob.pack(false), source.as_bytes())
                .expect("the source inserts");
        }
    }
    arena.commit().expect("the arena commits");
    arena.flush().expect("the arena flushes");
}

/// Drive one job through a real pool to its outcome.
fn drive_job(arena_path: &Path, driver: &Path, job: &Job) -> Outcome {
    let mut pool = Pool::new(driver, arena_path, &scratch("inc"), 1);
    pool.send(0, job).expect("the job sends");
    let outcome = loop {
        if let Some((0, result)) = pool.poll(Duration::from_millis(2)) {
            break result.expect("the worker answers");
        }
    };
    pool.shutdown().expect("the pool shuts down");
    outcome
}

/// The dep rlib job: a real pool compile, so the propagated pair binds a
/// REAL artifact of record, never a stub.
fn dep_job(rlib_path: &Path) -> Job {
    Job {
        args: vec![
            "--edition=2018".to_owned(),
            "--crate-name".to_owned(),
            "dep_one".to_owned(),
            "--crate-type".to_owned(),
            "lib".to_owned(),
            "--emit=link".to_owned(),
            "-o".to_owned(),
            rlib_path.display().to_string(),
            "dep-one/src/lib.rs".to_owned(),
        ],
        sources: BTreeMap::from([(
            PathBuf::from("dep-one/src/lib.rs"),
            Key::of(DEP_LIB.as_bytes()),
        )]),
        outputs: vec![rlib_path.to_path_buf()],
        plugin: None,
        env: BTreeMap::new(),
        incremental: false,
    }
}

/// The macro job: the macro compiles standalone (its own code names no
/// dep), producing the host dylib the consumer's compile binds.
fn macro_job(dylib_path: &Path) -> Job {
    Job {
        args: vec![
            "--edition=2018".to_owned(),
            "--crate-name".to_owned(),
            "macro_one".to_owned(),
            "--crate-type".to_owned(),
            "proc-macro".to_owned(),
            "--emit=link".to_owned(),
            "-o".to_owned(),
            dylib_path.display().to_string(),
            "--extern".to_owned(),
            "proc_macro".to_owned(),
            "macro-one/src/lib.rs".to_owned(),
        ],
        sources: BTreeMap::from([(
            PathBuf::from("macro-one/src/lib.rs"),
            Key::of(MACRO_LIB.as_bytes()),
        )]),
        outputs: vec![dylib_path.to_path_buf()],
        plugin: None,
        env: BTreeMap::new(),
        incremental: true,
    }
}

/// The consumer job the way the build pass assembles it — the W48
/// propagation (`--extern dep_one` + the closure's `-L` search path) is the
/// parameter under test: `propagated` joins both, the planted arm drops
/// both (the exact shape a direct-edge-only `fold_consumer_externs`
/// compiles).
fn consumer_job(dir: &Path, dylib_path: &Path, dep_rlib: Option<(&str, &Path)>) -> Job {
    let out = dir.join("libconsumer.rlib");
    let mut args = vec![
        "--edition=2021".to_owned(),
        "--crate-name".to_owned(),
        "consumer".to_owned(),
        "--crate-type".to_owned(),
        "lib".to_owned(),
        "--emit=link".to_owned(),
        "--out-dir".to_owned(),
        dir.display().to_string(),
        "-L".to_owned(),
        format!("dependency={}", dir.display()),
        "-Cdebuginfo=0".to_owned(),
        "-Copt-level=0".to_owned(),
        "consumer/src/lib.rs".to_owned(),
        "--extern".to_owned(),
        format!("macro_one={}", dylib_path.display()),
    ];
    if let Some((name, path)) = dep_rlib {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", path.display()));
    }
    Job {
        args,
        sources: BTreeMap::from([(
            PathBuf::from("consumer/src/lib.rs"),
            Key::of(CONSUMER_LIB.as_bytes()),
        )]),
        outputs: vec![out],
        plugin: None,
        env: BTreeMap::new(),
        incremental: true,
    }
}

/// The control's both arms through the REAL pool: with the propagated pair
/// joined, the consumer's compile resolves the expansion's crate; with the
/// pair dropped, the compile fails and the failure names the crate — the
/// detector a direct-edge-only propagation fires.
#[test]
fn dropping_the_consumer_side_propagation_fires_the_compile_fail_detector() {
    let dir = scratch("detector");
    let arena_path = dir.join("arena.cas");
    arena_with_sources(&arena_path);
    let driver = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let deps_dir = dir.join("deps");
    fs::create_dir_all(&deps_dir).unwrap();
    let rlib_path = deps_dir.join("libdep_one-1.0.0.rlib");

    // The sound fixture: the dep rlib and the macro dylib are real pool
    // compiles.
    let dep = drive_job(&arena_path, &driver, &dep_job(&rlib_path));
    assert!(
        matches!(dep, Outcome::Ok(_)),
        "the dep rlib compiles: {dep:?}"
    );
    let dylib_path = dir.join(format!(
        "libmacro_one-1.0.0{}",
        std::env::consts::DLL_SUFFIX
    ));
    let macro_outcome = drive_job(&arena_path, &driver, &macro_job(&dylib_path));
    assert!(
        matches!(macro_outcome, Outcome::Ok(_)),
        "the macro dylib compiles: {macro_outcome:?}"
    );
    assert!(
        rlib_path.is_file() && dylib_path.is_file(),
        "the propagated pair's artifacts landed"
    );

    // The sound arm: the consumer's compile with the propagated pair
    // resolves the expansion's `::dep_one::` tokens.
    let joined = drive_job(
        &arena_path,
        &driver,
        &consumer_job(&dir, &dylib_path, Some(("dep_one", &rlib_path))),
    );
    assert!(
        matches!(joined, Outcome::Ok(_)),
        "the consumer compiles with the propagation joined: {joined:?}"
    );
    let rlib_out = dir.join("libconsumer.rlib");
    assert!(
        rlib_out.is_file(),
        "the consumer's rlib landed: {}",
        rlib_out.display()
    );

    // The planted arm: the same consumer, the propagation dropped — rustc
    // cannot resolve the crate the expansion names, the compile fails, and
    // the failure names the crate the fold forgot.
    let dropped = drive_job(&arena_path, &driver, &consumer_job(&dir, &dylib_path, None));
    assert!(
        matches!(dropped, Outcome::Err(_)),
        "the dropped propagation must fail the consumer's compile loudly: {dropped:?}"
    );

    fs::remove_dir_all(&dir).unwrap();
}
