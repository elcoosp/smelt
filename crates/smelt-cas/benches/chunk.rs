//! Chunk tier bench: content-defined cut throughput.
//!
//! Run with `cargo bench` or `cargo test --benches`. It cuts a large buffer,
//! prints throughput, and asserts the chunks tile the buffer, so
//! `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{CHUNK_MAX, cut};

const LEN: usize = CHUNK_MAX * 8;

fn main() {
    let mut body = vec![0_u8; LEN];
    let mut state: u64 = 0xDEAD_BEEF_CAFE_BABE;
    for (i, byte) in body.iter_mut().enumerate() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *byte = u8::try_from((state ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
    }

    let start = Instant::now();
    let chunks = cut(&body);
    let elapsed = start.elapsed();

    let sum: u64 = chunks.iter().map(|c| u64::from(c.len)).sum();
    println!(
        "len={LEN} chunks={} elapsed={elapsed:?} throughput={:.1} MiB/s",
        chunks.len(),
        f64::from(u32::try_from(LEN).unwrap_or_default())
            / elapsed.as_secs_f64()
            / (1024.0 * 1024.0)
    );
    assert_eq!(
        sum,
        u64::try_from(LEN).unwrap_or(0),
        "chunks must tile the buffer"
    );
    let _ = black_box(chunks.len());
}
