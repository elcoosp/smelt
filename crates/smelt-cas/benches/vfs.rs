//! `FileLoader` VFS bench: serve sources through the boxed trait object —
//! the `Config.file_loader` wire shape — and report per-read cost.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the serve
//! throughput for one loader holding thousands of registered paths, and
//! asserts a served sample is byte-identical to the ingested arena bytes,
//! so `cargo test --benches` is green. §2.3.3 pins the hot path to the RAM
//! arena ("No source file is read from disk on the hot path"); the per-read
//! number is what the front-end pays per source question.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{CasFileLoader, FileLoader, MemoryStore};

const PATHS: usize = 4_096;
const SOURCE_LEN: usize = 1_024;
/// `get` re-derives the tip on every serve (the durability oracle needs
/// that to fall back from a torn slot), so the bench serves a stride, like
/// the store bench probes one.
const SERVE_STRIDE: usize = 16;

fn source(label: u8, len: usize) -> Vec<u8> {
    let block = [label; 64];
    let mut raw = Vec::with_capacity(len);
    while raw.len() < len {
        let room = len - raw.len();
        raw.extend_from_slice(&block[..room.min(block.len())]);
    }
    raw
}

fn main() {
    let mut loader = CasFileLoader::new(MemoryStore::new());
    for i in 0..PATHS {
        let path = format!("src/unit_{i:04}/lib.rs");
        let label = u8::try_from(i % 251).unwrap_or(7);
        loader
            .ingest_source(&path, &source(label, SOURCE_LEN))
            .unwrap();
    }
    loader.commit().unwrap();
    let boxed: Box<dyn FileLoader> = Box::new(loader);

    let start = Instant::now();
    let mut served = 0_usize;
    let mut reads = 0_usize;
    for i in (0..PATHS).step_by(SERVE_STRIDE) {
        let path = format!("src/unit_{i:04}/lib.rs");
        let bytes = boxed.read_file(path.as_ref()).unwrap();
        served += bytes.len();
        reads += 1;
    }
    let elapsed = start.elapsed();

    let reads_f64 = f64::from(u32::try_from(reads.max(1)).unwrap_or(u32::MAX));
    let per_read_us = elapsed.as_secs_f64() * 1e6 / reads_f64;
    println!(
        "paths={PATHS} serves={reads} served={served}B total={elapsed:10.2?} per_serve={per_read_us:7.3}µs ({SERVE_STRIDE}-stride, boxed FileLoader)"
    );

    // The arena bytes must round-trip through the boxed seam.
    let sample = boxed.read_file("src/unit_0000/lib.rs".as_ref()).unwrap();
    assert_eq!(
        sample.as_ref(),
        source(0, SOURCE_LEN),
        "the served bytes must be the ingested arena bytes"
    );
    let _ = black_box(served);
}
