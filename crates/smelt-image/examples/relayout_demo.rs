//! `smelt-image` relayout demo: the §2.5.5 slot-overflow relayout on the
//! real image, with the W20 reload edge following it.
//!
//! The demo reserves a 512-byte slots region (the plan's own capacity
//! arithmetic at fixture scale), links a leaf and its caller, then
//! re-emits a derivation whose bodies outgrow the region — the hot patch
//! exhausts the slots, the §2.5.5 relayout compacts the live set, every
//! GOT entry is re-published, and the W20 reload edge re-publishes the
//! direct-call sites against the relocated slots. It prints the
//! bindings before and after (same GOT entries, relocated slots) and,
//! where the fixture's machine code executes (§6: x86-64 words on
//! x86-64 hosts, `AArch64` words on Apple Silicon), the answers the
//! relocated set serves through the GOT:
//!
//! ```sh
//! cargo run -p smelt-image --example relayout_demo
//! ```

use smelt_cas::{
    FileStore, ImagePlan, Ingot, IngotBuilder, Key, Reloc, RelocKind, Store, Tag,
    crate_ingot_index_key,
};
use smelt_image::{LinkedKeys, link_crate_ingots, reload_crate_ingots};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-relayout-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let mut store = FileStore::create(&dir.join("ingots.cas"))?;

    // The fixture image: a 512-byte slots region — small enough that a
    // grown body exhausts it and the §2.5.5 relayout fires.
    let plan = ImagePlan {
        slots: 512,
        rodata: 1 << 12,
        got_entries: 8,
        data: 1 << 12,
        unwind: 1 << 12,
    };
    let mut image = smelt_cas::Image::dual_mapped(plan)?;

    // v1: a 16-byte leaf at the region base and a 40-byte caller after it.
    let leaf_v1 = ingot("leaf", 0x51, 1, 16, None);
    let caller_v1 = ingot("caller", 0x52, 1, 40, Some(0x51));
    write_derivation(&mut store, &[leaf_v1, caller_v1]);
    let first = link_crate_ingots(&store, &mut image, "relayout")?;
    let linked: LinkedKeys = first
        .bindings
        .iter()
        .map(|bound| (bound.key, bound.binding.symbol))
        .collect();
    println!("v1 bindings:");
    for bound in &first.bindings {
        let binding = image.binding(bound.binding.symbol)?;
        println!(
            "  symbol {:x}: slot {:#x}, GOT entry {}",
            binding.symbol, binding.slot_addr, binding.got_entry
        );
    }

    // v2: the leaf grows to 350 bytes and the caller to 60 — the second
    // patch exhausts the region and the relayout compacts the live set.
    let leaf_v2 = ingot("leaf", 0x51, 2, 350, None);
    let caller_v2 = ingot("caller", 0x52, 2, 60, Some(0x51));
    write_derivation(&mut store, &[leaf_v2, caller_v2]);
    let mut moved: Vec<u64> = Vec::new();
    let reload = reload_crate_ingots(&store, &mut image, "relayout", &linked, &mut moved)?;
    println!(
        "v2 reload: {} patched, {} re-published, relocated {:?}",
        reload.patched.len(),
        reload.republished.len(),
        moved
            .iter()
            .map(|symbol| format!("{symbol:#x}"))
            .collect::<Vec<_>>()
    );
    println!("v2 bindings (the same GOT entries, relocated slots):");
    for bound in &first.bindings {
        let binding = image.binding(bound.binding.symbol)?;
        println!(
            "  symbol {:x}: slot {:#x}, GOT entry {}",
            binding.symbol, binding.slot_addr, binding.got_entry
        );
    }

    // The relocated set still answers through the GOT (§6: the machine
    // code executes where it executes).
    #[cfg(target_arch = "x86_64")]
    {
        let handle = image.entry_handle(0x52)?;
        println!(
            "caller's answer through the relocated GOT: {}",
            handle.call_x86_64()
        );
    }
    #[cfg(target_arch = "aarch64")]
    {
        let handle = image.entry_handle(0x52)?;
        println!(
            "caller's answer through the relocated GOT: {}",
            handle.call_aarch64()
        );
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        println!("the relocated set is bound; this host does not execute it");
    }

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// A leaf or caller fixture ingot: `mov eax, imm32; ret` shaped bytes
/// with the version in the immediate, optionally one direct-call
/// relocation to `callee` (the span reserved inside the body).
fn ingot(domain: &str, symbol: u64, version: u64, length: usize, callee: Option<u64>) -> Ingot {
    let key = Key::domain(
        &format!("smelt relayout demo {domain}"),
        &[&version.to_le_bytes(), &symbol.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let imm = symbol.wrapping_mul(version).wrapping_add(1);
    let mut code = vec![0xB8];
    code.extend_from_slice(&u32::try_from(imm).unwrap_or(u32::MAX).to_le_bytes());
    if callee.is_some() {
        code.push(0x90);
        code.extend_from_slice(&[0xE8, 0x00, 0x00, 0x00, 0x00]);
    }
    code.resize(length.saturating_sub(1), 0x90);
    code.push(0xC3);
    builder.code(&code);
    if let Some(callee) = callee {
        builder.reloc(Reloc::new(6, RelocKind::RipRel, callee));
    }
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// Write `ingots` as the crate's derivation (the emit's publication
/// point, replaced wholesale).
fn write_derivation(store: &mut FileStore, ingots: &[Ingot]) {
    let mut keys = Vec::with_capacity(ingots.len());
    for ingot in ingots {
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the ingot record inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            crate_ingot_index_key("relayout"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
}
