//! `metadata` bench: the §2.3.4 live-bridge serve's cost, run like every
//! bench in this workspace — it prints its budget against its measurement
//! and asserts the honest drive is clean.
//!
//! W08 makes the bridge live: the backend's `metadata_loader()` probes the
//! `SMELT_CAS` mapping under `metadata_key(path)` and serves the committed
//! bytes at one memcpy (§2.3.4: "zero disk I/O, at most one memcpy"),
//! recording the read under the `deps` group and journaling the serve.
//! The serve opens the arena fresh per call (INV-08: nothing
//! session-scoped outlives the call; the coordinator commits between
//! jobs), so the measured cost is one open + one probe + one memcpy + one
//! journal commit — the recorded bound covers all four (INV-12: the label
//! rides every recorded number). The front-end's decode of the served
//! bytes is floor #1 (§1.2, ~0.5–1.5 ms) and is rustc's, not this seam's;
//! no budget here claims it.

// The load-bearing `extern crate` block (see `src/lib.rs`): this bench
// binary links the plugin's rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rustc_metadata::creader::MetadataLoader as RustcMetadataLoader;
use smelt_cas::{MappedStore, Store, Tag};
use smelt_codegen::backend::CasBridgeAdapter;

/// The per-serve budget, recorded for a DEV-SANDBOX runner (INV-12): one
/// mapped open + tip parse, one domain-key probe, one memcpy-sized copy,
/// one journal commit through the §2.2.1 flip.
const SERVE_BUDGET_US: u64 = 2_000;

/// The rlib path the fixture-sized arena carries metadata for.
fn rlib_path() -> PathBuf {
    PathBuf::from("target/smelt/out/libliba.rlib")
}

/// A committed arena with `bytes` under the metadata record address of
/// the rlib path — the coordinator's W08 ingest edge, verbatim.
fn arena_with_metadata(dir: &Path, bytes: &[u8]) -> PathBuf {
    let arena = dir.join("arena.cas");
    let mut store = MappedStore::create(&arena).expect("the arena creates");
    store
        .insert(
            smelt_cas::metadata_key(&rlib_path()),
            Tag::Metadata.pack(false),
            bytes,
        )
        .expect("the metadata record commits");
    store.commit().expect("the generation flips");
    arena
}

/// The host target, resolved through the plan-pinned toolchain's builtin
/// table — the same resolution `build_target_config` performs.
fn host_target() -> rustc_target::spec::Target {
    rustc_target::spec::Target::search(
        &rustc_target::spec::TargetTuple::from_tuple(rustc_session::config::host_tuple()),
        Path::new("/"),
        true,
    )
    .expect("the host triple is a builtin target")
    .0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-codegen-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    // The journal is part of the measured serve: name the evidence store
    // the way the coordinator does, so every serve writes its record.
    // SAFETY: this bench is the only reader of the variable and runs on
    // one thread (edition 2024 marks the env calls unsafe).
    unsafe {
        std::env::set_var("SMELT_FALLBACKS", dir.join("fallbacks.cas"));
    }

    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"rust\0\0\0");
    bytes.extend_from_slice(b"version tables the front-end decodes");
    let arena = arena_with_metadata(&dir, &bytes);
    let target = host_target();

    // The measured serve: open + probe + memcpy + journal, once per call.
    let bridge = CasBridgeAdapter::at(Some(&arena));
    let started = Instant::now();
    let mut served_len = 0_usize;
    for _ in 0..100 {
        let served = bridge.get_rlib_metadata(black_box(&target), black_box(&rlib_path()))?;
        served_len = served_len.max(served.len());
    }
    let elapsed = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX) / 100;
    println!(
        "metadata serve (open+probe+memcpy+journal): {elapsed} µs per serve \
         (budget {SERVE_BUDGET_US} µs, §2.3.4 via W08; {served_len} B served)"
    );
    assert!(
        elapsed <= SERVE_BUDGET_US,
        "the serve stays in budget: {elapsed} µs > {SERVE_BUDGET_US} µs"
    );

    // The honest-drive check: every serve recorded the record's content
    // key under the deps group — duplicates fold, so one entry.
    let reads = bridge.read_list();
    let deps = reads.group(smelt_cas::Group::Deps);
    assert_eq!(
        deps,
        &[smelt_cas::Key::of(&bytes)],
        "every serve records the served bytes' key under deps"
    );

    // The stock delegation half: a path the coordinator never committed
    // refuses through the stock supply (no invented bytes, INV-01) —
    // outside the budget, it is the sysroot's disk path, not this seam's.
    let Err(error) = bridge.get_rlib_metadata(black_box(&target), Path::new("nope.rlib")) else {
        panic!("an uncommitted path cannot be served from the arena");
    };
    assert!(error.contains("nope.rlib"), "the path is named: {error}");
    Ok(())
}
