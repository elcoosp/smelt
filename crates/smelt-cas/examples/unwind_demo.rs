//! Ingot unwind/stackmap demo: the §2.5.6 record emission and registration.
//!
//! Mirrors §2.5.6 ("Emit `IngotHeader + code + Reloc[] + rodata + unwind +
//! stackmap` into the CAS"; dev link: "append rodata → append GOT entry →
//! register unwind") and §2.5.1's unwind/stackmap region (`0x7400_0000`).
//! The demo emits a record whose header carries all five section fields,
//! links it, shows the unwind table and stack map registered at their
//! region addresses, hot-patches to a second version, and shows each
//! version's registration appending at its own address.

use smelt_cas::{Image, ImagePlan, Ingot, IngotBuilder, Key};

/// The fixture symbol; the identity byte rides in both sections.
const SYMBOL: u64 = 0x5D17;

/// A fixture whose record carries a small unwind table and stack map, both
/// encoding the generation.
fn fixture(generation: u8) -> Ingot {
    let key = Key::domain("smelt unwind demo", &[&[generation]]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&[0xB8, generation, 0, 0, 0, 0xC3]);
    let table = [generation, generation, generation, generation];
    builder.unwind(&table);
    builder.stackmap(&[generation, generation]);
    builder.finish().expect("fixture must build")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let plan = ImagePlan {
        slots: 3 * 4096,
        rodata: 2 * 4096,
        got_entries: 4,
        data: 4096,
        unwind: 4096,
    };
    let mut image = Image::in_memory(plan)?;

    let ingot = fixture(1);
    let header = ingot.header();
    println!(
        "emitted record: code_len={} rodata_len={} unwind_len={} stackmap_len={} \
         tiled at off {} → {} → {} → {}",
        header.code_len,
        header.rodata_len,
        header.unwind_len,
        header.stackmap_len,
        header.code_off,
        header.reloc_off,
        header.rodata_off,
        header.unwind_off,
    );

    let first = image.link(&ingot)?;
    let unwind_addr = image.unwind_addr_of(&first)?;
    let stackmap_addr = image.stackmap_addr_of(&first)?;
    println!(
        "linked: unwind table registered at {unwind_addr:#x}, stack map at {stackmap_addr:#x} \
         (§2.5.1 unwind/stackmap region)"
    );
    println!(
        "table bytes: {:x?}; map bytes: {:x?}",
        image.code_at(unwind_addr, 4)?,
        image.code_at(stackmap_addr, 2)?,
    );

    // A hot patch appends the second version's own registration; the first
    // version's bytes stay at their append-only addresses (§2.5.1).
    let second = image.hot_patch(SYMBOL, &fixture(2))?;
    let second_unwind = image.unwind_addr_of(&second)?;
    println!(
        "hot-patched: new table at {second_unwind:#x} (appended, the first never moved: \
         {unwind_addr:#x})"
    );
    println!("new table bytes: {:x?}", image.code_at(second_unwind, 4)?);

    Ok(())
}
