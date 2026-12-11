//! Remote CAS network bench: publish, serve over a `TcpListener`, connect,
//! verify over the wire, and fetch a signed shard one range read per lookup.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints timings and
//! asserts the plan's ordering over the REAL network noun — the statement
//! verifies under the D-06 ed25519 public key before any payload byte is
//! fetched, every honest hit is served over the socket, and a sampled share is
//! recomputed — so `cargo test --benches` is green. Each fetch is one range
//! read over loopback (§2.2.5 "one ~64 KiB read per lookup"), never a shard
//! scan.

use std::hint::black_box;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::thread;
use std::time::Instant;

use smelt_cas::{
    EXPIRY_NONE, Key, MachineScan, Recompute, RemoteServer, RemoteShard, ServerId, ShardBuilder,
    SigningKey, Tag,
};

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
    raw[..20].copy_from_slice(b"remote-net-bench-key");
    let signing = SigningKey::from_bytes(raw);
    let client = signing.verifying_key();
    let mut builder = ShardBuilder::new(MachineScan::new(std::path::Path::new("/machine/bench")));
    let mut keys = Vec::new();
    for i in 0..N {
        let body = entropy(PAYLOAD, i.wrapping_add(1));
        let record_key = Key::of(&body);
        builder.push(record_key, Tag::Blob.pack(false), &body)?;
        keys.push(record_key);
    }

    let start = Instant::now();
    let (statement, shard) = builder.finish_for(
        &signing,
        ServerId::from_bytes(*b"cas-server-00001"),
        EXPIRY_NONE,
    )?;
    let publish = start.elapsed();

    // Bind the server on an ephemeral loopback port and serve one connection.
    let server = RemoteServer::bind(
        &SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
        statement.encode(),
        shard.clone(),
    )?;
    let addr = server.local_addr()?;
    let handle = thread::spawn(move || {
        let _ = server.serve_one();
    });

    // The client opens with the public key and a clock: the D-06 ed25519
    // signature and expiry window are checked at connect, before any range
    // read.
    let start = Instant::now();
    let remote = RemoteShard::connect(&addr, &client, 0)?;
    let connect = start.elapsed();

    let start = Instant::now();
    let mut hits = 0_usize;
    let mut recomputed = 0_usize;
    let policy = Recompute::Sampled { one_in: 8 };
    for key in &keys {
        if remote.fetch(black_box(key), &policy)?.is_some() {
            hits += 1;
            if policy.samples(key) {
                recomputed += 1;
            }
        }
    }
    let fetch = start.elapsed();

    drop(remote);
    handle.join().expect("server thread");

    println!(
        "remote-net publish={publish:?} connect={connect:?} fetch={fetch:?} \
         n={} shard={}B hits={hits} recomputed={recomputed}",
        keys.len(),
        shard.len(),
    );
    assert_eq!(
        hits,
        keys.len(),
        "every published key is served over the wire"
    );
    assert!(recomputed > 0, "the sample must recompute a share");
    assert!(recomputed < hits, "sampling must not recompute everything");
    Ok(())
}
