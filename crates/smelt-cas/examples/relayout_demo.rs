//! `smelt-image` relayout demo: the §2.5.5 slot-overflow relayout.
//!
//! Mirrors §2.5.5 ("relocates the oversized function to a fresh slot, updates
//! its GOT entry, re-publishes") and §3.5 ("Handled by §2.5.5 relayout;
//! beyond that, a full peregrine release link"). The demo fills an
//! eight-granule slots region with fixtures, hot-patches two of them (their
//! first versions become dead slots), exhausts the region, and shows the
//! seventh link re-lay-out the image instead of refusing: dead slots
//! reclaimed, live functions relocated into compact fresh slots, GOT entries
//! re-published, every symbol still serving its published version. A final
//! hot patch beyond relayout's reach prints the honest `Full` handoff to the
//! full peregrine release link.

use smelt_cas::{Error, Image, ImagePlan, Ingot, IngotBuilder, Key};

/// Six-byte fixture: `mov eax, imm32; ret`.
const FIXTURE_LEN: usize = 6;

/// Eight symbols; eight live granules fill the region exactly.
const SYMBOLS: [u64; 8] = [0xB1, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8];

/// The version a `(symbol, generation)` fixture serves.
fn fixture(symbol: u64, generation: u8) -> Ingot {
    let version = (u32::try_from(symbol).expect("symbol fits u32") << 8) | u32::from(generation);
    let imm = version.to_le_bytes();
    let key = Key::domain(
        "smelt relayout demo",
        &[&symbol.to_le_bytes(), &[generation]],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("fixture must build")
}

/// The version `symbol` serves through its GOT entry.
fn served(image: &Image, symbol: u64) -> u32 {
    let addr = image.entry(symbol).expect("bound");
    let code = image.code_at(addr, FIXTURE_LEN).expect("mapped");
    u32::from_le_bytes([code[1], code[2], code[3], code[4]])
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Eight 64-byte granules: eight live functions fill the region exactly.
    let plan = ImagePlan {
        slots: 512,
        rodata: 256,
        got_entries: 16,
        data: 64,
        unwind: 256,
    };
    let mut image = Image::in_memory(plan)?;

    for &symbol in &SYMBOLS[..6] {
        image.link(&fixture(symbol, 1))?;
    }
    println!("linked six fixtures; six live granules, cursor 384/512");

    image.hot_patch(SYMBOLS[0], &fixture(SYMBOLS[0], 2))?;
    image.hot_patch(SYMBOLS[1], &fixture(SYMBOLS[1], 2))?;
    println!("hot-patched the first two symbols: fresh slots each, two dead granules reclaimable");

    // The region is already full after the hot patches (cursor 512): the
    // seventh link triggers the §2.5.5 relayout, the eighth fills the
    // granule it freed.
    let before = image.binding(SYMBOLS[2])?.slot_addr;
    image.link(&fixture(SYMBOLS[6], 1))?;
    let after = image.binding(SYMBOLS[2])?.slot_addr;
    assert_ne!(before, after, "the seventh link must have relayouted");
    println!(
        "region exhausted: the seventh link relayouted — {:#x} moved \
         {before:#x} → {after:#x}, its GOT entry re-published",
        SYMBOLS[2]
    );
    image.link(&fixture(SYMBOLS[7], 1))?;

    for &symbol in &SYMBOLS {
        let generation: u8 = if symbol == SYMBOLS[0] || symbol == SYMBOLS[1] {
            2
        } else {
            1
        };
        let expect = (u32::try_from(symbol).expect("fits") << 8) | u32::from(generation);
        assert_eq!(
            served(&image, symbol),
            expect,
            "every symbol serves its version"
        );
    }
    println!("every symbol serves its published version through its entry");

    // Beyond relayout's reach (§3.5): all eight granules are live, so the
    // handoff to the full peregrine release link is the honest answer.
    let err = image
        .hot_patch(SYMBOLS[7], &fixture(SYMBOLS[7], 2))
        .expect_err("the live set fills the region");
    assert_eq!(err, Error::Full);
    println!("beyond relayout's reach: Error::Full — the full release link takes over");

    Ok(())
}
