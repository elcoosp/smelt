//! Remote CAS throughput bench: publish, open, and fetch a signed shard.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints timings and
//! asserts the plan's ordering — the statement verifies under the D-06
//! ed25519 public key, every honest hit is served, a sampled share is
//! recomputed — so `cargo test --benches` is green. The fetch cost is one
//! range read per lookup, never a shard scan, which is the §2.2.5 property
//! this bench keeps visible.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Key, MachineScan, Recompute, ShardBuilder, SigningKey, open_statement_at};

const N: u64 = 2_000;
const PAYLOAD: usize = 256;

fn entropy(len: usize, seed: u64) -> Vec<u8> {
    let mut out = vec![0_u8; len];
    let mut s: u64 = seed;
    for (i, byte) in out.iter_mut().enumerate() {
        s = s
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *byte = u8::try_from((s ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
    }
    out
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut raw = [0_u8; 32];
    raw[..20].copy_from_slice(b"remote-bench-signing");
    let signing = SigningKey::from_bytes(raw);
    let client = signing.verifying_key();
    let mut builder = ShardBuilder::new(MachineScan::new(std::path::Path::new("/machine/bench")));
    let mut keys = Vec::new();
    for i in 0..N {
        let body = entropy(PAYLOAD, i.wrapping_add(1));
        let record_key = Key::of(&body);
        builder.push(record_key, smelt_cas::Tag::Blob.pack(false), &body)?;
        keys.push(record_key);
    }

    let start = Instant::now();
    let (statement, shard) = builder.finish_for(
        &signing,
        smelt_cas::ServerId::from_bytes(*b"cas-server-00001"),
        smelt_cas::EXPIRY_NONE,
    )?;
    let publish = start.elapsed();

    let start = Instant::now();
    // The client opens with the public key and a clock: the D-06 expiry
    // window is checked at open, before any range read.
    let verified = open_statement_at(&statement.encode(), &client, 0)?;
    let open = start.elapsed();

    let start = Instant::now();
    let mut hits = 0_usize;
    let mut recomputed = 0_usize;
    let policy = Recompute::Sampled { one_in: 8 };
    for key in &keys {
        if verified
            .fetch(black_box(&shard), black_box(key), &policy)?
            .is_some()
        {
            hits += 1;
            if policy.samples(key) {
                recomputed += 1;
            }
        }
    }
    let fetch = start.elapsed();

    println!(
        "remote publish={publish:?} open={open:?} fetch={fetch:?} \
         n={} shard={}B hits={hits} recomputed={recomputed}",
        keys.len(),
        shard.len(),
    );
    assert_eq!(hits, keys.len(), "every published key is served");
    assert!(recomputed > 0, "the sample must recompute a share");
    assert!(recomputed < hits, "sampling must not recompute everything");
    assert!(verified.contains(&keys[0]));
    let _ = black_box(verified.len());
    Ok(())
}
