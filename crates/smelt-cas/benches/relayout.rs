//! Image relayout throughput bench.
//!
//! Run with `cargo bench` or `cargo test --benches`. It links four thousand
//! synthetic functions, hot-patches every symbol once (a fresh slot and a
//! dead predecessor each), exhausts the slots region, and times the link that
//! triggers the §2.5.5 relayout: the dead slots are reclaimed, every live
//! function is relocated into a compact fresh slot, and each moved entry is
//! re-published in §2.5.4 order. Per-moved-function cost is printed against
//! the plan's link derivation (§4.1: "~120 ns/fn zero-copy") — every moved
//! publish carries the §2.5.4 sync-core membarrier, so the honest number
//! includes that kernel step. It asserts every GOT entry resolves to its
//! slot, every moved slot holds its version's bytes verbatim, and the
//! honest relayout drive is clean, so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Image, ImagePlan, Ingot, IngotBuilder, Key, drive_relayout, relayout_schedule};

const N: u64 = 4_000;

/// A synthetic function ingot: 64 bytes of code, no relocations — the moved
/// slot must hold these bytes verbatim after the §2.5.5 compaction.
fn ingot(symbol: u64, generation: u8) -> Ingot {
    let key = Key::domain(
        "smelt relayout bench",
        &[&symbol.to_le_bytes(), &[generation]],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let code: Vec<u8> = (0..64)
        .map(|b| u8::try_from((symbol + u64::from(generation) + b) & 0xFF).unwrap_or(0))
        .collect();
    builder.code(&code);
    builder.finish().expect("bench ingot must build")
}

fn main() {
    // N live granules plus N hot-patch granules exhaust the region exactly.
    let plan = ImagePlan {
        slots: usize::try_from(N * 2 * 64).unwrap_or(0),
        rodata: usize::try_from(N * 2 * 4 + 64).unwrap_or(0),
        got_entries: usize::try_from(N + 2).unwrap_or(0),
        data: 64,
        unwind: 4096,
    };
    let ingots: Vec<Ingot> = (0..N).map(|i| ingot(i, 1)).collect();
    let mut image = Image::in_memory(plan).expect("image must map");

    for ingot in &ingots {
        image.link(ingot).expect("bench link must fit");
    }
    for symbol in 0..N {
        image
            .hot_patch(symbol, &ingot(symbol, 2))
            .expect("bench hot patch must fit");
    }

    // The region is exhausted: this placement relayouts around the N live
    // bindings, reclaiming the N dead slots. That link is the measurement.
    let newcomer = ingot(N, 1);
    let start = Instant::now();
    let bound = image.link(&newcomer).expect("the relayout frees a granule");
    let relayout = start.elapsed();

    // Every live entry publishes its slot, and every moved slot holds its
    // version's bytes verbatim — no stale entry, no copied-but-unmoved code.
    for symbol in 0..N {
        let binding = image.binding(symbol).expect("bound after relayout");
        assert_eq!(
            image.entry(symbol).expect("entry must be bound"),
            binding.slot_addr,
            "the re-published entry must name the relocated slot"
        );
        assert_eq!(
            image
                .code_at(binding.slot_addr, binding.code_len)
                .expect("slot must stay mapped"),
            ingot(symbol, 2).code(),
            "the relocated slot must hold the version's bytes verbatim"
        );
    }
    assert_eq!(
        image.entry(N).expect("entry must be bound"),
        bound.slot_addr,
        "the newcomer publishes the slot the relayout freed"
    );

    // The honest relayout drive is clean.
    let report = drive_relayout(&relayout_schedule());
    assert!(
        report.violations.is_empty(),
        "the honest relayout must drive clean: {:?}",
        report.violations
    );

    let nanos = u64::try_from(relayout.as_nanos()).unwrap_or(u64::MAX);
    let per_fn = nanos.checked_div(N).unwrap_or(u64::MAX);
    println!(
        "n={N} relayout={relayout:?} ({per_fn}/moved fn, entry re-publish incl. §2.5.4 sync-core step); link derivation ~120 ns/fn zero-copy (§4.1)",
    );
    let _ = black_box(bound);
}
