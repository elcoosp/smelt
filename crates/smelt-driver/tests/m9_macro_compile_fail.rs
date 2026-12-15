//! W47 planted control — the compile-fail detector for a dropped dep
//! `--extern`, quoted from the plan order:
//!
//! > "planted control: dropping a transitive dep's `--extern` fires a
//! >  compile-fail detector."
//!
//! The macro job's `--extern` set is the join this order exists for: a
//! macro crate that references a dep crate compiles ONLY when the job binds
//! that dep's rlib. This control drives the REAL worker pool (a spawned
//! `smelt-driver` worker over a real arena, the exact seam
//! `proc_macro::compile_dylib` rides) with the same macro job twice: once
//! with the dep's `--extern` joined (the compile succeeds — the fixture is
//! sound), once with the pair dropped (rustc's unresolved-crate diagnostic
//! fails the compile, and the failure NAMES the crate). A resolution that
//! silently drops a transitive dep is therefore a loud compile failure, and
//! the detector's both-arms shape proves the failure is the drop, never a
//! broken fixture.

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

/// The dep crate's source: the constant the macro's expansion evaluates.
const DEP_LIB: &str = "pub const STAMP: u32 = 7;\n";

/// The macro crate's source: it references the dep crate, so the compile
/// succeeds only when the job's `--extern` binds the dep's rlib.
const MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    let stamp = dep_one::STAMP;\n\
    format!(\"{stamp}u32\").parse().unwrap()\n\
}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9macfail-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The arena the worker's VFS serves from: the macro's and the dep's
/// sources under their canonical names, committed before the pool spawns.
fn arena_with_sources(path: &Path) {
    let mut arena = MappedStore::create(path).expect("the arena creates");
    for source in [MACRO_LIB, DEP_LIB] {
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

/// The macro job the way [`smelt_driver`]'s W34/W42 host path builds it —
/// the W47 `--extern` join is the parameter under test. The output lands
/// under `dir` (a real writable path: the sound arm's success is a real
/// linked dylib on disk).
fn macro_job(dir: &Path, dep_extern: Option<(&str, &Path)>) -> Job {
    let out = dir.join("macro_one.so");
    let mut args = vec![
        "--edition=2018".to_owned(),
        "--crate-name".to_owned(),
        "macro_one".to_owned(),
        "--crate-type".to_owned(),
        "proc-macro".to_owned(),
        "--emit=link".to_owned(),
        "-o".to_owned(),
        out.display().to_string(),
        "--extern".to_owned(),
        "proc_macro".to_owned(),
    ];
    if let Some((name, path)) = dep_extern {
        args.push("--extern".to_owned());
        args.push(format!("{name}={}", path.display()));
    }
    args.push("macro-one/src/lib.rs".to_owned());
    Job {
        args,
        sources: BTreeMap::from([
            (
                PathBuf::from("macro-one/src/lib.rs"),
                Key::of(MACRO_LIB.as_bytes()),
            ),
            (
                PathBuf::from("dep-one/src/lib.rs"),
                Key::of(DEP_LIB.as_bytes()),
            ),
        ]),
        outputs: vec![out],
        plugin: None,
        env: BTreeMap::new(),
        incremental: true,
    }
}

/// The dep rlib the sound arm compiles first: the macro's `--extern` binds
/// a REAL rlib the pool produced, so the sound arm's success is a real
/// linked compile, never a stub.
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

/// The control's both arms through the REAL pool: with the dep's
/// `--extern` joined, the macro compile succeeds; with the pair dropped,
/// the compile fails and the failure names the crate — the detector a
/// silently-dropped transitive dep fires.
#[test]
fn dropping_a_transitive_dep_extern_fires_the_compile_fail_detector() {
    let dir = scratch("detector");
    let arena_path = dir.join("arena.cas");
    arena_with_sources(&arena_path);
    let driver = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let deps_dir = dir.join("deps");
    fs::create_dir_all(&deps_dir).unwrap();
    let rlib_path = deps_dir.join("libdep_one-1.0.0.rlib");

    // The sound fixture: the dep rlib is a real pool compile.
    let dep = drive_job(&arena_path, &driver, &dep_job(&rlib_path));
    assert!(
        matches!(dep, Outcome::Ok(_)),
        "the dep rlib compiles: {dep:?}"
    );
    assert!(
        rlib_path.is_file(),
        "the dep rlib landed: {}",
        rlib_path.display()
    );

    // The sound arm: the macro job with the dep's `--extern` joined
    // compiles — the fixture is sound, the join is what it needs.
    let joined = drive_job(
        &arena_path,
        &driver,
        &macro_job(&dir, Some(("dep_one", &rlib_path))),
    );
    assert!(
        matches!(joined, Outcome::Ok(_)),
        "the macro compile succeeds with the dep extern joined: {joined:?}"
    );

    // The planted arm: the same job, the dep's `--extern` dropped — rustc
    // cannot resolve `dep_one`, the compile fails, and the failure names
    // the crate the join forgot.
    let dropped = drive_job(&arena_path, &driver, &macro_job(&dir, None));
    assert!(
        matches!(dropped, Outcome::Err(_)),
        "the dropped extern must fail the compile loudly: {dropped:?}"
    );
    // The unresolved-crate diagnostic's TEXT is asserted where it is
    // reliably observable — the `smelt` binary's captured stderr
    // (`m9_macro_transitive_deps.rs::a_closure_that_dropped_a_transitive_
    // dep_fails_loudly` names `dep_one` from the child's own output). The
    // worker's `Err` message carries the diagnostic only when the emitter
    // flushed it before the fatal abort, so this pool-level leg pins the
    // loud refusal, never a message shape the abort races.

    fs::remove_dir_all(&dir).unwrap();
}
