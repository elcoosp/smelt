//! Ingot unwind/stackmap registration bench.
//!
//! Run with `cargo bench` or `cargo test --benches`. It links ten thousand
//! synthetic functions whose records carry the §2.5.6 unwind and stackmap
//! sections, times the link plus the §2.5.6 "register unwind" step, and
//! prints per-function cost against the plan's derivation (§4.1: "10,000-fn
//! link ~1.2 ms serial — ~120 ns/fn zero-copy"). It asserts every version's
//! unwind table and stack map are addressable in the unwind/stackmap region
//! (§2.5.1) and hold the fixture's bytes, so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Image, ImagePlan, Ingot, IngotBuilder, Key};

const N: u64 = 10_000;

/// Unwind-table bytes the fixture carries (§2.5.6 "unwind").
const UNWIND_LEN: usize = 16;
/// Stack-map bytes the fixture carries (§2.5.6 "stackmap").
const STACKMAP_LEN: usize = 8;

/// A synthetic function ingot: 64 bytes of code and the §2.5.6 unwind and
/// stackmap sections, keyed by the compile identity.
fn ingot(i: u64) -> Ingot {
    let key = Key::domain("smelt unwind bench", &[&i.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(i);
    let code: Vec<u8> = (0..64)
        .map(|b| u8::try_from((i + b) & 0xFF).unwrap_or(0))
        .collect();
    builder.code(&code);
    let unwind: Vec<u8> = (0..u64::try_from(UNWIND_LEN).unwrap_or(0))
        .map(|b| u8::try_from((i + b) & 0xFF).unwrap_or(0))
        .collect();
    builder.unwind(&unwind);
    let stackmap: Vec<u8> = (0..u64::try_from(STACKMAP_LEN).unwrap_or(0))
        .map(|b| u8::try_from((i + b * 3) & 0xFF).unwrap_or(0))
        .collect();
    builder.stackmap(&stackmap);
    builder.finish().expect("bench ingot must build")
}

fn main() {
    let plan = ImagePlan {
        slots: 2 * 1024 * 1024,
        rodata: 256 * 1024,
        got_entries: 10_240,
        data: 64,
        // One registration per link, 8-aligned: the region takes the ten
        // thousand 24-byte registrations with room to spare.
        unwind: 512 * 1024,
    };
    let ingots: Vec<Ingot> = (0..N).map(ingot).collect();
    let mut image = Image::in_memory(plan).expect("image must map");

    let start = Instant::now();
    let mut bindings: Vec<smelt_cas::Binding> = Vec::with_capacity(usize::try_from(N).unwrap_or(0));
    for ingot in &ingots {
        bindings.push(image.link(ingot).expect("bench link must fit"));
    }
    let link = start.elapsed();

    // Every registration is addressable and holds the fixture's bytes — the
    // §2.5.6 "register unwind" step's observable contract.
    for (binding, ingot) in bindings.iter().zip(&ingots) {
        let unwind_addr = image.unwind_addr_of(binding).expect("registered");
        assert_eq!(
            image
                .code_at(unwind_addr, UNWIND_LEN)
                .expect("inside the region"),
            ingot.unwind(),
            "the registered table is the ingot's"
        );
        let stackmap_addr = image.stackmap_addr_of(binding).expect("registered");
        assert_eq!(
            image
                .code_at(stackmap_addr, STACKMAP_LEN)
                .expect("inside the region"),
            ingot.stackmap(),
            "the registered map is the ingot's"
        );
    }

    let per_fn = |elapsed: std::time::Duration| {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        nanos.checked_div(N).unwrap_or(u64::MAX)
    };
    println!(
        "n={N} link+register_unwind={link:?} ({}/fn incl. §2.5.6 unwind+stackmap registration); link derivation ~120 ns/fn zero-copy (§4.1)",
        per_fn(link),
    );
    let _ = black_box(bindings.len());
}
