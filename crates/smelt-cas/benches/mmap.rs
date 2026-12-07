//! Mapped-arena bench: commit, flush, and reopen through the §1.3 mapping.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints timings and
//! asserts a stride of committed keys is found, so `cargo test --benches` is
//! green. The mapped store grows the file by `ftruncate` + remap per commit,
//! so the commit step is timed with its mapping growth included; the open
//! step is the §2.3.6 open path — `MAP_POPULATE`, `madvise(MADV_WILLNEED)`,
//! tip parse — and the probe step reads through the mapping.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Key, MappedStore, Store, Tag};

const N: u64 = 2_000;
const PROBE_STRIDE: usize = 50;

fn main() {
    let dir = std::env::temp_dir().join(format!("smelt-cas-bench-mapped-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cas.bin");
    let tag = Tag::Blob.pack(false);
    let mut keys = Vec::with_capacity(usize::try_from(N).unwrap_or(0));

    let mut store = MappedStore::create(&path).unwrap();
    let start = Instant::now();
    for i in 0..N {
        let body = i.to_le_bytes();
        let key = Key::of(&body);
        keys.push(key);
        store.insert(key, tag, &body).unwrap();
    }
    let generation = store.commit().unwrap();
    store.flush().unwrap();
    let insert_commit_flush = start.elapsed();

    let start = Instant::now();
    let reopened = MappedStore::open(&path).unwrap();
    let open = start.elapsed();

    let start = Instant::now();
    let mut found = 0_usize;
    for (i, key) in keys.iter().enumerate() {
        if i % PROBE_STRIDE != 0 {
            continue;
        }
        if reopened.get(key).unwrap().is_some() {
            found += 1;
        }
    }
    let probe = start.elapsed();

    let expected = usize::try_from(N).unwrap_or(0).div_ceil(PROBE_STRIDE);
    println!(
        "n={N} generation={generation} insert+commit+flush={insert_commit_flush:?} open={open:?} probe={probe:?} ({PROBE_STRIDE}-stride) found={found}/{expected}"
    );
    assert_eq!(found, expected, "every probed key must be found");
    let _ = black_box((store.to_bytes().len(), reopened.generation()));
    drop(reopened);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
