//! Store throughput bench: insert, commit, and probe a generation.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints timings and
//! asserts a stride of committed keys is found, so `cargo test --benches` is
//! green. `get` re-derives the tip on every probe (the durability oracle needs
//! that to fall back from a torn slot), so the bench probes a stride rather
//! than the whole set to stay fast in debug builds.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Key, MemoryStore, Store, Tag};

const N: u64 = 10_000;
const PROBE_STRIDE: usize = 100;

fn main() {
    let mut store = MemoryStore::new();
    let tag = Tag::Blob.pack(false);
    let mut keys = Vec::with_capacity(usize::try_from(N).unwrap_or(0));

    let start = Instant::now();
    for i in 0..N {
        let body = i.to_le_bytes();
        let key = Key::of(&body);
        keys.push(key);
        store.insert(key, tag, &body).unwrap();
    }
    let generation = store.commit().unwrap();
    let insert_commit = start.elapsed();

    let start = Instant::now();
    let mut found = 0_usize;
    for (i, key) in keys.iter().enumerate() {
        if i % PROBE_STRIDE != 0 {
            continue;
        }
        if store.get(key).unwrap().is_some() {
            found += 1;
        }
    }
    let probe = start.elapsed();

    let expected = usize::try_from(N).unwrap_or(0).div_ceil(PROBE_STRIDE);
    println!(
        "n={N} generation={generation} insert+commit={insert_commit:?} probe={probe:?} ({PROBE_STRIDE}-stride) found={found}/{expected}"
    );
    assert_eq!(found, expected, "every probed key must be found");
    let _ = black_box(store.len());
}
