//! `-Zincremental` session bench: re-open resident dep-graph sessions
//! through the store arena and report per-serve cost.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the serve
//! throughput for one session holding thousands of registered
//! generations, and asserts a served sample is byte-identical to the
//! registered image while its inputs stay committed, so
//! `cargo test --benches` is green. §2.3.5 pins the session to the arena
//! ("lives on a `memfd` (RAM), not disk") with a red-green input check on
//! every serve; the per-serve number is what a warm session pays to
//! re-open, input check included.

use std::collections::BTreeSet;
use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{CasIncrSession, Key, MemoryStore, SessionRecord, Store, Tag, incr_key};

const SESSIONS: usize = 512;
const IMAGE_LEN: usize = 2_048;
/// `get` re-derives the tip on every serve (the durability oracle needs
/// that to fall back from a torn slot), and each serve pays the red-green
/// input check on top — three verified passes per re-open — so the bench
/// serves a stride, like the store bench probes one.
const SERVE_STRIDE: usize = 16;

fn image(label: u8, len: usize) -> Vec<u8> {
    let block = [label; 64];
    let mut raw = Vec::with_capacity(len);
    while raw.len() < len {
        let room = len - raw.len();
        raw.extend_from_slice(&block[..room.min(block.len())]);
    }
    raw
}

fn main() {
    let mut session = CasIncrSession::new(MemoryStore::new());
    // One shared source input, then one metadata input per unit — the two
    // key groups §2.3.5 names, so every serve pays the red-green check.
    let source = b"pub fn ignite() -> u32 { 314_159 }\n";
    session
        .store_mut()
        .insert(Key::of(source), Tag::Blob.pack(false), source)
        .unwrap();
    let metadata_keys: Vec<_> = (0..SESSIONS)
        .map(|i| {
            let metadata = format!("SMRM unit {i} vtables 1");
            let key = Key::of(metadata.as_bytes());
            session
                .store_mut()
                .insert(key, Tag::Metadata.pack(false), metadata.as_bytes())
                .unwrap();
            key
        })
        .collect();
    for (i, key) in metadata_keys.iter().enumerate() {
        let record = SessionRecord {
            image: image(u8::try_from(i % 251).unwrap_or(7), IMAGE_LEN),
            sources: vec![Key::of(source)],
            metadata: vec![*key],
        };
        session.register(i, 1, &record).unwrap();
    }
    session.commit().unwrap();
    // Keep every session and input committed: the serves below are all
    // warm, the way a resident worker's re-opens are.
    let keep: BTreeSet<_> = (0..SESSIONS)
        .map(|i| incr_key(i, 1))
        .chain(std::iter::once(Key::of(source)))
        .chain(metadata_keys)
        .collect();
    session.store_mut().collect(&keep).unwrap();

    let start = Instant::now();
    let mut served_bytes = 0_usize;
    let mut serves = 0_usize;
    for i in (0..SESSIONS).step_by(SERVE_STRIDE) {
        let bytes = session.serve(i, 1).unwrap();
        served_bytes += bytes.len();
        serves += 1;
    }
    let elapsed = start.elapsed();

    let serves_f64 = f64::from(u32::try_from(serves.max(1)).unwrap_or(u32::MAX));
    let per_serve_us = elapsed.as_secs_f64() * 1e6 / serves_f64;
    println!(
        "sessions={SESSIONS} serves={serves} served={served_bytes}B total={elapsed:10.2?} per_serve={per_serve_us:7.3}µs ({SERVE_STRIDE}-stride, warm re-open)"
    );

    // The registered image must round-trip through the warm serve.
    let sample = session.serve(0, 1).unwrap();
    assert_eq!(
        sample.as_ref(),
        image(0, IMAGE_LEN),
        "the served image must be the registered arena bytes"
    );
    let _ = black_box(served_bytes);
}
