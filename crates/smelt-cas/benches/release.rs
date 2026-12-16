//! `release` export bench: build a compact-layout image from many ingots.
//!
//! Run with `cargo bench` or `cargo test --benches`. It builds a thousand
//! synthetic ingots in reverse compile-key order, times [`Release::build`],
//! prints throughput, and asserts build-twice byte-identity plus insertion-order
//! invariance (the §4.2 M4 gate and §3.6 invariant 3), so `cargo test --benches`
//! is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    CompileId, Ingot, IngotBuilder, Key, Panic, Producer, Release, Target, Tier, compile_key,
};

const INGOTS: usize = 1_000;
const CODE_BYTES: usize = 256;

fn make_ingot(i: usize) -> (Key, Ingot) {
    let mut raw = [0_u8; 32];
    raw[..8].copy_from_slice(&u64::try_from(i).unwrap_or(u64::MAX).to_be_bytes());
    let id = CompileId::from_bytes(raw);
    let key = compile_key(
        &id,
        Tier::Release,
        Target::LinuxX86_64,
        Panic::Abort,
        Producer::new(1),
    );
    let code: Vec<u8> = (0..CODE_BYTES)
        .map(|b| u8::try_from((i + b) & 0xFF).unwrap_or(0))
        .collect();
    let mut builder = IngotBuilder::new(key);
    builder.code(&code);
    builder.rodata(&u64::try_from(i).unwrap_or(u64::MAX).to_le_bytes());
    (key, builder.finish().expect("ingot must build"))
}

fn main() {
    // Build in reverse compile-key order so the bench exercises the sort.
    let reversed: Vec<(Key, Ingot)> = (0..INGOTS).rev().map(make_ingot).collect();

    let start = Instant::now();
    let release = Release::build(&reversed).expect("release must build");
    let elapsed = start.elapsed();

    let bytes = release.to_bytes().len();
    println!(
        "ingots={} code={}B/ingot image={}B elapsed={elapsed:?} throughput={:.1} MiB/s / {:.1} kingots/s",
        INGOTS,
        CODE_BYTES,
        bytes,
        f64::from(u32::try_from(bytes).unwrap_or(u32::MAX))
            / elapsed.as_secs_f64()
            / f64::from(1 << 20),
        f64::from(u32::try_from(INGOTS).unwrap_or(u32::MAX)) / elapsed.as_secs_f64() / 1_000.0,
    );

    // §4.2 M4 gate + §3.6 invariant 3: build twice → same bytes; the image is a
    // pure function of the ingot set (insertion order does not change a byte).
    let rebuilt = Release::build(&reversed).expect("release must build");
    assert_eq!(
        release.to_bytes(),
        rebuilt.to_bytes(),
        "build-twice byte-identity"
    );
    let mut ordered = reversed.clone();
    ordered.sort_by_key(|(k, _)| *k);
    let direct = Release::build(&ordered).expect("release must build");
    assert_eq!(
        release.to_bytes(),
        direct.to_bytes(),
        "insertion order must not change the image"
    );
    assert_eq!(
        release.ingot_count(),
        u32::try_from(INGOTS).unwrap_or(u32::MAX)
    );
    let _ = black_box(release.uuid());
}
