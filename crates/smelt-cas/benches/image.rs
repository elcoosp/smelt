//! Image link and hot-patch throughput bench.
//!
//! Run with `cargo bench` or `cargo test --benches`. It links ten thousand
//! synthetic functions into one RAM image, times the link, hot-patches every
//! symbol once, and prints per-function cost against the plan's derivation
//! (§4.1: "10,000-fn link ~1.2 ms serial / ~0.1 ms parallel — ~120 ns/fn
//! zero-copy"). It asserts every GOT entry resolves to its slot and the slot
//! holds the ingot's code beyond the patched call site, so
//! `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Binding, Image, ImagePlan, Ingot, IngotBuilder, Key, Reloc, RelocKind};

const N: u64 = 10_000;

/// Bytes the `AdrpLdrGot` reloc spans at the call site (§2.5.3 trampoline).
const TRAMPOLINE_SPAN: usize = 12;

/// A synthetic function ingot: 64 bytes of code, one GOT call reloc, 8 bytes
/// of rodata — the shape the §4.1 10,000-fn link derivation assumes.
fn ingot(i: u64) -> Ingot {
    let key = Key::domain("smelt image bench", &[&i.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(i);
    let code: Vec<u8> = (0..64)
        .map(|b| u8::try_from((i + b) & 0xFF).unwrap_or(0))
        .collect();
    builder.code(&code);
    builder.rodata(&i.to_le_bytes());
    builder.reloc(Reloc::new(0, RelocKind::AdrpLdrGot, i));
    builder.finish().expect("bench ingot must build")
}

fn main() {
    // Ten thousand 64-byte slots need 640 KiB; the hot-patch pass takes a
    // fresh slot and fresh rodata per symbol, so both regions are doubled.
    let plan = ImagePlan {
        slots: 2 * 1024 * 1024,
        rodata: 256 * 1024,
        got_entries: 10_240,
        data: 64,
        unwind: 256 * 1024,
    };
    let ingots: Vec<Ingot> = (0..N).map(ingot).collect();
    let mut image = Image::in_memory(plan).expect("image must map");

    let start = Instant::now();
    let mut bindings: Vec<Binding> = Vec::with_capacity(usize::try_from(N).unwrap_or(0));
    for ingot in &ingots {
        bindings.push(image.link(ingot).expect("bench link must fit"));
    }
    let link = start.elapsed();

    // Every GOT entry must resolve to a slot holding its code — the patch
    // site's first twelve bytes hold the §2.5.3 GOT trampoline, so the tail
    // beyond the reloc span is the verbatim byte-identity check.
    for (binding, ingot) in bindings.iter().zip(&ingots) {
        assert_eq!(
            image.entry(binding.symbol).expect("entry must be bound"),
            binding.slot_addr,
            "the GOT entry must publish the slot address"
        );
        let slot = image
            .code_at(binding.slot_addr, binding.code_len)
            .expect("slot must stay inside the mapping");
        assert_eq!(
            &slot[TRAMPOLINE_SPAN..],
            &ingot.code()[TRAMPOLINE_SPAN..],
            "the slot must hold the ingot's code beyond the patched call site"
        );
        let word = u32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]]);
        assert_eq!(
            word & (1 << 31),
            1 << 31,
            "the call site must open with an ADRP (bit 31 set)"
        );
    }

    // One hot patch per symbol: a fresh slot and a re-published GOT entry.
    let start = Instant::now();
    for (binding, ingot) in bindings.iter().zip(&ingots) {
        let patched = image
            .hot_patch(binding.symbol, ingot)
            .expect("bench hot patch must fit");
        assert_ne!(patched.slot_addr, binding.slot_addr);
        assert_eq!(patched.got_entry, binding.got_entry);
        assert_eq!(
            image.entry(binding.symbol).expect("entry must be bound"),
            patched.slot_addr,
            "the re-published entry must follow the fresh slot"
        );
    }
    let patch = start.elapsed();

    let per_fn = |elapsed: std::time::Duration| {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        nanos.checked_div(N).unwrap_or(u64::MAX)
    };
    println!(
        "n={N} link={link:?} ({}/fn) hot_patch={patch:?} ({}/fn); plan derivation ~120 ns/fn zero-copy (§4.1)",
        per_fn(link),
        per_fn(patch),
    );
    let _ = black_box(bindings.len());
}
