//! Cold-tier bench: zstd compress, decompress, and wire ratio for remote
//! cold records.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints per-size
//! throughput and the wire/raw ratio, and asserts a decompressed sample
//! round-trips, so `cargo test --benches` is green. The §2.2.5 cold tier
//! stores cold remote records zstd-compressed; the ratio is what the shard
//! saves per record, the throughput is what publish and fetch pay for it.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{ColdHeader, cold_compress, cold_decompress};

const SIZES: [usize; 4] = [512, 4096, 65536, 1_048_576];

fn payload(label: u8, len: usize) -> Vec<u8> {
    let block = [label; 64];
    let mut raw = Vec::with_capacity(len);
    while raw.len() < len {
        let room = len - raw.len();
        raw.extend_from_slice(&block[..room.min(block.len())]);
    }
    raw
}

fn main() {
    for len in SIZES {
        let raw = payload(7, len);
        let start = Instant::now();
        let wire = cold_compress(&raw).unwrap();
        let compress = start.elapsed();

        let start = Instant::now();
        let restored = cold_decompress(&wire).unwrap();
        let decompress = start.elapsed();

        assert_eq!(restored, raw, "the frame must round-trip");
        let wire_len = wire.len();
        let raw_f64 = f64::from(u32::try_from(raw.len()).unwrap_or(u32::MAX));
        let wire_f64 = f64::from(u32::try_from(wire_len.max(1)).unwrap_or(u32::MAX));
        let ratio = raw_f64 / wire_f64;
        println!(
            "raw={len:>8}B wire={wire_len:>8}B ratio={ratio:6.2}x compress={compress:10.2?} decompress={decompress:10.2?}"
        );
        let _ = black_box((wire_len, ColdHeader::decode(&wire).unwrap().raw_len));
    }
}
