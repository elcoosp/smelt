//! `watch` bench: certificate encode/decode + no-op probe throughput.
//!
//! Run with `cargo bench` or `cargo test --benches`. It encodes and decodes a
//! large run of certificates, then probes a stored certificate for the no-op
//! path, and asserts the round-trip is byte-identical, so `cargo test --benches`
//! is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Certificate, Key, MemoryStore, Store, Tag};

const N: usize = 10_000;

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
    let _ = black_box(&encoded);
}
