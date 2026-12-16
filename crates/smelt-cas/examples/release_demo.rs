//! `release` export demo: link a build's ingots into a deterministic image.
//!
//! Mirrors §2.5.6 "Release export" and the §4.2 M4 gate. Three synthetic ingots
//! are stored in the CAS under their compile keys, then [`Link::release`]
//! fetches them and builds the compact-layout image. The demo prints the content
//! UUID and ingot count, and shows that building the same set twice — even in a
//! different order — yields byte-identical images, the §3.6 invariant 3
//! "build twice → same bytes; cross-host identical."

use smelt_cas::{
    CompileId, IngotBuilder, Key, Link, MemoryStore, Panic, Producer, Release, Store, Tag, Target,
    Tier, compile_key,
};

/// A synthetic ingot for the demo, keyed under a distinct compile identity.
fn ingot(seed: u8, code: &[u8]) -> (Key, Vec<u8>) {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    let id = CompileId::from_bytes(raw);
    let key = compile_key(
        &id,
        Tier::Release,
        Target::LinuxX86_64,
        Panic::Abort,
        Producer::new(1),
    );
    let mut builder = IngotBuilder::new(key);
    builder.code(code);
    builder.rodata(&[seed]);
    (key, builder.finish().expect("ingot must build").to_bytes())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let alpha = ingot(1, &[0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3]); // mov eax,42; ret
    let beta = ingot(2, &[0xB8, 0x05, 0x00, 0x00, 0x00, 0xC3]); // mov eax,5;  ret
    let gamma = ingot(3, &[0xC3]); // ret

    let mut store = MemoryStore::new();
    let mut keys = Vec::new();
    for (key, bytes) in [&alpha, &beta, &gamma] {
        store.insert(*key, Tag::Ingot.pack(false), bytes)?;
        keys.push(*key);
    }
    store.commit()?;

    // Link::release fetches each ingot from the CAS and builds the image.
    let release = store.release(&keys)?;
    println!(
        "release: {} ingots, content UUID {}",
        release.ingot_count(),
        release.uuid(),
    );

    // §3.6 invariant 3: build twice → same bytes, regardless of order.
    let reordered = [gamma, beta, alpha];
    let direct = Release::build(
        &reordered
            .iter()
            .map(|(k, bytes)| {
                (
                    *k,
                    smelt_cas::Ingot::from_bytes(bytes).expect("ingot must reopen"),
                )
            })
            .collect::<Vec<_>>(),
    )?;
    assert_eq!(release.to_bytes(), direct.to_bytes());
    println!(
        "build-twice byte-identity holds across insertion order ({} bytes)",
        release.to_bytes().len(),
    );
    Ok(())
}
