//! `content-key` bench: `compile_key` throughput.
//!
//! Run with `cargo bench` or `cargo test --benches`. It derives a compile key
//! per identity for a large set, prints throughput, and asserts determinism and
//! cross-tier non-collision, so `cargo test --benches` is green.

use std::time::Instant;

use smelt_cas::{CompileId, Panic, Producer, Target, Tier, compile_key};

const N: usize = 10_000;

fn compile_id(i: usize) -> CompileId {
    let mut raw = [0_u8; 32];
    let bytes = u64::try_from(i).unwrap_or(u64::MAX).to_le_bytes();
    raw[..8].copy_from_slice(&bytes);
    CompileId::from_bytes(raw)
}

fn main() {
    let ids: Vec<CompileId> = (0..N).map(compile_id).collect();

    let start = Instant::now();
    let mut keys = Vec::with_capacity(N);
    for &id in &ids {
        keys.push(compile_key(
            &id,
            Tier::Dev,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(1),
        ));
    }
    let elapsed = start.elapsed();

    println!(
        "n={N} elapsed={elapsed:?} throughput={:.1} Mkeys/s",
        f64::from(u32::try_from(N).unwrap_or(u32::MAX)) / elapsed.as_secs_f64() / 1_000_000.0
    );

    // Determinism: re-deriving the first key must match.
    assert_eq!(
        keys[0],
        compile_key(
            &ids[0],
            Tier::Dev,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(1),
        ),
        "compile_key must be deterministic"
    );
    // Cross-tier non-collision: dev and release of the same identity differ.
    assert_ne!(
        keys[0],
        compile_key(
            &ids[0],
            Tier::Release,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(1),
        ),
        "dev and release must not collide"
    );
    // All keys distinct.
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), N, "every identity must key distinctly");
}
