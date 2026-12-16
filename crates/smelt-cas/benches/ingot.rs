//! `ingot` record bench: build and parse an ingot's bytes.
//!
//! Run with `cargo bench` or `cargo test --benches`. It builds an ingot with a
//! large code blob and many relocs, serializes it, parses it back, and asserts
//! the round-trip is byte-identical, so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Ingot, IngotBuilder, Key, Reloc, RelocKind};

const CODE_LEN: usize = 64 * 1024;
const RELOC_COUNT: usize = 4_000;

fn key(seed: u8) -> Key {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    Key::from_bytes(raw)
}

fn main() {
    let mut builder = IngotBuilder::new(key(1));
    builder.symbol(0x1234);
    let mut code = vec![0_u8; CODE_LEN];
    let mut state: u64 = 0xDEAD_BEEF_CAFE_BABE;
    for (i, byte) in code.iter_mut().enumerate() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *byte = u8::try_from((state ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
    }
    builder.code(&code);
    builder.rodata(b"smelt rodata");
    for i in 0..RELOC_COUNT {
        builder.reloc(Reloc::new(
            u32::try_from(i * 8).unwrap_or(u32::MAX),
            RelocKind::Bl,
            u64::try_from(i).unwrap_or(u64::MAX),
        ));
    }
    let ingot = builder.finish().unwrap();

    let start = Instant::now();
    let bytes = ingot.to_bytes();
    let serialize = start.elapsed();

    let start = Instant::now();
    let reopened = Ingot::from_bytes(&bytes).unwrap();
    let parse = start.elapsed();

    println!(
        "code={}B relocs={} total={}B serialize={serialize:?} parse={parse:?} throughput={:.1} MiB/s",
        CODE_LEN,
        RELOC_COUNT,
        bytes.len(),
        f64::from(u32::try_from(bytes.len()).unwrap_or(u32::MAX))
            / serialize.as_secs_f64()
            / (1024.0 * 1024.0)
    );

    assert_eq!(reopened.header(), ingot.header(), "header must round-trip");
    assert_eq!(reopened.code(), ingot.code(), "code must round-trip");
    assert_eq!(reopened.relocs(), ingot.relocs(), "relocs must round-trip");
    assert_eq!(reopened.rodata(), ingot.rodata(), "rodata must round-trip");
    let _ = black_box(reopened);
}
