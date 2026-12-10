//! `watch` bench: certificate encode/decode + no-op probe throughput, and
//! the §2.1 history-lost sweep decision over a hot file set.
//!
//! Run with `cargo bench` or `cargo test --benches`. It encodes and decodes a
//! large run of certificates, then probes a stored certificate for the no-op
//! path, sweeps a hot file set with saves buried in it, and asserts the
//! round-trip is byte-identical and the honest sweep is clean while the
//! planted stat-only sweep is caught, so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Certificate, Key, MemoryStore, Store, SweepFile, Tag, drive_sweep};

const N: usize = 10_000;
const SWEEP_FILES: usize = 512;
const SWEEP_SAVES: usize = 8;

fn rl(seed: u64) -> Key {
    Key::domain("smelt watch bench", &[&seed.to_le_bytes()])
}

fn main() {
    let certs: Vec<Certificate> = (0..N)
        .map(|i| {
            Certificate::new(
                u64::try_from(i).unwrap_or(u64::MAX),
                rl(u64::try_from(i).unwrap_or(0)),
            )
        })
        .collect();

    let start = Instant::now();
    let encoded: Vec<(Key, Vec<u8>)> = certs.iter().map(|c| (c.key(), c.encode())).collect();
    let encode = start.elapsed();

    let start = Instant::now();
    for (_, bytes) in &encoded {
        let _ = Certificate::decode(bytes).unwrap();
    }
    let decode = start.elapsed();

    // No-op path: stamp a certificate, store it, and probe it N times.
    let last = certs[N - 1];
    let mut store = MemoryStore::new();
    store
        .insert(last.key(), Tag::Certificate.pack(false), &last.encode())
        .unwrap();
    store.commit().unwrap();

    let start = Instant::now();
    let mut noops = 0_u64;
    for _ in 0..N {
        let fetched = Certificate::decode(&store.get(&last.key()).unwrap().unwrap().1).unwrap();
        if fetched.generation() == last.generation() {
            noops += 1;
        }
    }
    let probe = start.elapsed();

    println!(
        "n={N} encode={encode:?} decode={decode:?} no-op probe={probe:?} ({N} probes) noops={noops}"
    );

    assert_eq!(
        noops,
        u64::try_from(N).unwrap_or(u64::MAX),
        "every no-op probe must match"
    );
    // Round-trip determinism.
    assert_eq!(
        Certificate::decode(&certs[0].encode()).unwrap(),
        certs[0],
        "certificate must round-trip"
    );

    sweep_decision();
    let _ = black_box(&encoded);
}

/// The §2.1 history-lost full stat sweep's decision core over a hot file
/// set: `SWEEP_FILES` remembered facts, `SWEEP_SAVES` of them changed under
/// an identical stat (the racy-clean case the content check exists for).
/// The honest sweep must name exactly the saves; the planted stat-only
/// sweep must be caught silencing them.
fn sweep_decision() {
    let remembered: Vec<(usize, SweepFile)> = (0..SWEEP_FILES)
        .map(|i| {
            (
                i,
                SweepFile {
                    len: 16,
                    key: Some(rl(u64::try_from(i).unwrap_or(0))),
                },
            )
        })
        .collect();
    let fresh: Vec<(usize, Option<SweepFile>)> = (0..SWEEP_FILES)
        .map(|i| {
            let seed = if i < SWEEP_SAVES {
                u64::try_from(i).unwrap_or(0) + 1_000
            } else {
                u64::try_from(i).unwrap_or(0)
            };
            (
                i,
                Some(SweepFile {
                    len: 16,
                    key: Some(rl(seed)),
                }),
            )
        })
        .collect();

    let start = Instant::now();
    let honest = drive_sweep(black_box(&remembered), black_box(&fresh), false);
    let sweep = start.elapsed();
    assert_eq!(
        honest.saves.len(),
        SWEEP_SAVES,
        "the honest sweep names exactly the changed files"
    );
    assert!(
        honest.violations.is_empty(),
        "the honest sweep violates nothing: {:?}",
        honest.violations
    );
    assert!(
        honest.vanished.is_empty() && honest.stat_only == 0,
        "the bench fixture has no vanishes and no unreadable files"
    );

    let planted = drive_sweep(&remembered, &fresh, true);
    assert_eq!(
        planted.violations.len(),
        SWEEP_SAVES,
        "the stat-only sweep's silenced saves are all caught"
    );

    println!(
        "sweep: {} files, {} saves, decision {sweep:?} ({} µs/file), honest clean, planted caught ({} MissedSave)",
        SWEEP_FILES,
        SWEEP_SAVES,
        sweep.as_micros().max(1),
        planted.violations.len(),
    );
}
