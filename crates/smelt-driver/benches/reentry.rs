//! The §2.3.1/§2.3.5 session-re-entry bench (W09): one resident loop
//! serves identical trivial sessions over the same incremental store, so
//! the cold first session and the warm remainder measure exactly what a
//! warm session pays to re-open the loaded dep-graph and answer green.
//!
//! Run with `cargo bench` or `cargo test --benches`. §5 W09's budget line
//! is "session re-entry ≤200 µs (CORPUS-50, recorded)" — that budget
//! names the ENGINE's re-entry cost isolated on a REF-class runner, which
//! this development-class bench cannot separate from the real rustc
//! session it drives; the numbers here are the full per-session wall,
//! recorded with the INV-12 tuple printed beside them. The asserted part
//! is the honest drive: every session answers `ok` with every output
//! present, the cold first session filling the store and the warm
//! remainder re-opening its dep-graph (the work-product reuse evidence
//! lives in `tests/m2_incremental.rs`; the rlib's bytes themselves are
//! rustc's per-session artifact, not an invariant of this seam).

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`):
// this bench drives the driver's in-process session loop, so it must link
// the rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufReader, Cursor};
use std::time::Instant;

use smelt_cas::{Key, MappedStore, Store, Tag};
use smelt_driver::proto::{Job, Outcome, Request, read_handshake, read_outcome, write_request};
use smelt_driver::worker::{WorkerEnv, run_worker};

const SESSIONS: usize = 6;
const SOURCE: &str = "pub fn anchor() -> i32 { 17 }\n";

fn main() {
    let workspace = std::env::temp_dir().join(format!(
        "smelt-bench-reentry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = fs::remove_dir_all(&workspace);
    fs::create_dir_all(workspace.join("out")).expect("the bench workspace creates");

    // The trivial unit: one 1-line lib, its bytes ingested into the shared
    // arena the session's VFS serves from (§2.3.3), its outputs beside the
    // incremental store so the store shares their filesystem — the
    // measured constraint the W09 completion notes carry.
    let source_path = workspace.join("benchcrate/src/lib.rs");
    fs::create_dir_all(source_path.parent().expect("the source has a parent"))
        .expect("the source dir creates");
    fs::write(&source_path, SOURCE).expect("the source writes");
    let source_bytes = fs::read(&source_path).expect("the source reads");
    let source_key = Key::of(&source_bytes);

    let arena_path = workspace.join("arena.cas");
    let mut arena = MappedStore::create(&arena_path).expect("the bench arena creates");
    arena
        .insert(source_key, Tag::Blob.pack(false), &source_bytes)
        .expect("the source ingests");
    arena.commit().expect("the arena commits");

    let rlib = workspace.join("out/libbenchcrate.rlib");
    let rmeta = rlib.with_extension("rmeta");
    let job = Job {
        args: vec![
            "--edition=2021".to_owned(),
            "--crate-name".to_owned(),
            "benchcrate".to_owned(),
            "--crate-type".to_owned(),
            "lib".to_owned(),
            "--emit=link,metadata".to_owned(),
            "--out-dir".to_owned(),
            workspace.join("out").display().to_string(),
            "-Cdebuginfo=0".to_owned(),
            "-Copt-level=0".to_owned(),
            source_path.display().to_string(),
        ],
        sources: BTreeMap::from([(source_path, source_key)]),
        outputs: vec![rlib.clone(), rmeta.clone()],
        plugin: None,
        env: BTreeMap::new(),
        incremental: true,
    };
    let env = WorkerEnv {
        arena: arena_path,
        fallbacks: None,
        incremental: workspace.join("target/smelt/incremental"),
    };

    // One resident loop, one session per call: the cold session fills the
    // store, every later session re-opens its dep-graph and answers green.
    let mut walls = Vec::with_capacity(SESSIONS);
    for session in 0..SESSIONS {
        let mut input = Vec::new();
        write_request(&mut input, &Request::Run(job.clone())).expect("the request frames");
        let mut output = Vec::new();
        let start = Instant::now();
        let code = run_worker(&mut Cursor::new(input), &mut output, &env);
        let wall = start.elapsed();
        assert_eq!(code, 0, "session {session} drains cleanly");

        let mut reader = BufReader::new(Cursor::new(output));
        read_handshake(&mut reader).expect("the handshake reads");
        let outcome = read_outcome(&mut reader).expect("the outcome reads");
        let Outcome::Ok(report) = outcome else {
            panic!("session {session} must answer ok, got {outcome:?}");
        };
        assert_eq!(
            report.outputs.len(),
            job.outputs.len(),
            "session {session} produced every output"
        );
        assert!(
            rlib.is_file() && rmeta.is_file(),
            "session {session} wrote its rlib and rmeta"
        );
        walls.push(wall);
    }

    let cold = walls[0].as_secs_f64() * 1e3;
    let warm: Vec<f64> = walls[1..].iter().map(|w| w.as_secs_f64() * 1e3).collect();
    let warm_total: f64 = warm.iter().sum();
    let warm_len = f64::from(u32::try_from(warm.len().max(1)).unwrap_or(u32::MAX));
    let warm_mean = warm_total / warm_len;
    println!(
        "sessions={SESSIONS} cold={cold:8.2}ms warm_mean={warm_mean:7.2}ms warm_total={warm_total:8.2}ms \
         (runner=development, corpus=bench-crate, command=`cargo test -p smelt-driver --bench reentry`; \
         commit unrecorded — INV-12's REF-class entry is W31's)"
    );
    println!(
        "the plan's W09 budget (session re-entry ≤200 µs, CORPUS-50) isolates the engine's \
         re-entry on a REF runner; these walls are the full rustc session and record what a \
         warm re-open adds on the same input"
    );

    let _ = fs::remove_dir_all(&workspace);
}
