//! `MetadataLoader` bench: serve dependency metadata through the boxed
//! trait object — the `metadata_loader()` wire shape — and report per-read
//! cost.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the serve
//! throughput for one loader holding thousands of registered
//! `(target, path)` tables, and asserts a served sample is byte-identical
//! to the ingested arena bytes, so `cargo test --benches` is green. §2.3.4
//! pins the hot path to the CAS mapping ("zero disk I/O, at most one
//! memcpy"); the per-read number is what the backend pays per metadata
//! question, on top of the decode floor the plan states honestly.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{CasMetadataLoader, MemoryStore, MetadataLoader, Target};

const RECORDS: usize = 4_096;
const RMETA_LEN: usize = 2_048;
/// `get` re-derives the tip on every serve (the durability oracle needs
/// that to fall back from a torn slot), so the bench serves a stride, like
/// the store bench probes one.
const SERVE_STRIDE: usize = 16;

fn rmeta(label: u8, len: usize) -> Vec<u8> {
    let block = [label; 64];
    let mut raw = Vec::with_capacity(len);
    while raw.len() < len {
        let room = len - raw.len();
        raw.extend_from_slice(&block[..room.min(block.len())]);
    }
    raw
}

fn main() {
    let mut loader = CasMetadataLoader::new(MemoryStore::new());
    for i in 0..RECORDS {
        let target =
            Target::from_code(u8::try_from(i % 3).unwrap_or(0)).unwrap_or(Target::LinuxX86_64);
        let path = format!("deps/unit_{i:04}/libcore.rmeta");
        let label = u8::try_from(i % 251).unwrap_or(7);
        loader
            .ingest_metadata(target, &path, &rmeta(label, RMETA_LEN))
            .unwrap();
    }
    loader.commit().unwrap();
    let boxed: Box<dyn MetadataLoader> = Box::new(loader);

    let start = Instant::now();
    let mut served = 0_usize;
    let mut reads = 0_usize;
    for i in (0..RECORDS).step_by(SERVE_STRIDE) {
        let target =
            Target::from_code(u8::try_from(i % 3).unwrap_or(0)).unwrap_or(Target::LinuxX86_64);
        let path = format!("deps/unit_{i:04}/libcore.rmeta");
        let bytes = boxed.get_rlib_metadata(&target, path.as_ref()).unwrap();
        served += bytes.len();
        reads += 1;
    }
    let elapsed = start.elapsed();

    let reads_f64 = f64::from(u32::try_from(reads.max(1)).unwrap_or(u32::MAX));
    let per_read_us = elapsed.as_secs_f64() * 1e6 / reads_f64;
    println!(
        "records={RECORDS} serves={reads} served={served}B total={elapsed:10.2?} per_serve={per_read_us:7.3}µs ({SERVE_STRIDE}-stride, boxed MetadataLoader)"
    );

    // The arena bytes must round-trip through the boxed seam.
    let sample = boxed
        .get_rlib_metadata(
            &Target::AppleSilicon,
            "deps/unit_0000/libcore.rmeta".as_ref(),
        )
        .unwrap();
    assert_eq!(
        sample.as_ref(),
        rmeta(0, RMETA_LEN),
        "the served bytes must be the ingested arena bytes"
    );
    let _ = black_box(served);
}
