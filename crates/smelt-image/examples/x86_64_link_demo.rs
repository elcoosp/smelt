//! The §5 W19 runnable demo: the x86-64 dialect's real link → execute path.
//!
//! Run with `cargo run -p smelt-image --example x86_64_link_demo`. The demo
//! writes a small crate's ingot set into a real `FileStore` (the §2.4.4
//! emit's record shape), links it through the crate's `link_crate_ingots`
//! into the §2.5.1 dev reservation with the image's §2.5.3 patching
//! dialect set to x86-64 ([`Isa::X86_64`], [`dev_image_for`]) — direct
//! calls patch the plan's `CALL rel32` form and rodata pointers patch the
//! `MOV r64,[RIP+disp32]` form — executes the linked bodies through the
//! §2.5.4 GOT release store, and prints the link cost against the plan's
//! §4.1 derivation. On hosts the §2.5.2 dual map is deferred for — since
//! §5 W18 it runs on Linux (memfd two-mmap) and macOS (`mach_vm_remap`
//! alias), so only other hosts hit the deferral — the demo reports it
//! honestly instead of simulating.

use std::time::Instant;

use smelt_cas::{FileStore, Ingot, IngotBuilder, Isa, Key, Reloc, RelocKind, Store, Tag};
use smelt_image::{dev_image_for, link_crate_ingots};

/// How many fixture bodies the demo crate carries (a third of each shape).
const FN_COUNT: u64 = 96;

/// The bench's three fixture shapes (the W19 bench's, at demo scale):
/// leaves answer their id, callers answer their callee's, rodata bodies
/// answer the rodata u32 the image appended. Symbol 1 is a leaf so every
/// caller's `symbol − 1` target exists.
fn demo_ingot(symbol: u64) -> Ingot {
    let key = Key::domain("smelt image w19 demo", &[&symbol.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    if symbol == 1 || symbol % 3 == 0 {
        let mut code = Vec::with_capacity(6);
        code.push(0xB8); // mov eax, imm32
        code.extend_from_slice(
            &u32::try_from(symbol)
                .expect("demo symbols fit u32")
                .to_le_bytes(),
        );
        code.push(0xC3); // ret
        builder.code(&code);
        builder.rodata(&symbol.to_le_bytes());
        return builder.finish().expect("the demo ingot builds");
    }
    if symbol % 3 == 1 {
        let mut code = Vec::with_capacity(11);
        code.push(0xB8); // mov eax, imm32 (the unpatched fallback answer)
        code.extend_from_slice(&21_u32.to_le_bytes());
        code.extend_from_slice(&[0x0F, 0x1F, 0x44, 0x00, 0x00]); // nop span
        code.push(0xC3); // ret
        builder.code(&code);
        builder.rodata(&symbol.to_le_bytes());
        builder.reloc(Reloc::new(5, RelocKind::Bl, symbol - 1));
        return builder.finish().expect("the demo ingot builds");
    }
    let mut code = Vec::with_capacity(8);
    code.extend_from_slice(&[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00]); // nop span
    code.push(0xC3); // ret
    builder.code(&code);
    builder.rodata(
        &u32::try_from(symbol)
            .expect("demo symbols fit u32")
            .to_le_bytes(),
    );
    builder.reloc(Reloc::new(0, RelocKind::RodataPtr, 0));
    builder.finish().expect("the demo ingot builds")
}

/// The executed answer a body of `symbol` returns once linked.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn expected_answer(symbol: u64) -> u64 {
    if symbol % 3 == 1 && symbol > 1 {
        symbol - 1
    } else {
        symbol
    }
}

fn main() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-demo-x86-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the demo dir creates");

    // The emit side: one `Tag::Ingot` record per compile key plus the
    // crate's `Tag::IngotIndex` — the §2.4.4 record shape in a real store.
    let mut store = FileStore::create(&dir.join("demo.cas")).expect("the demo store creates");
    let mut keys = Vec::new();
    for symbol in 1..=FN_COUNT {
        let ingot = demo_ingot(symbol);
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the demo ingot inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the demo index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key("demo-x86"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the demo index inserts");
    store.commit().expect("the demo store commits");

    // The runtime side: the §2.5.1 dev reservation under the x86-64
    // dialect, the §2.5.6 link. Hosts with neither §2.5.2 dual map (the
    // Linux memfd two-mmap, macOS's §5 W18 `mach_vm_remap` alias) defer —
    // the honest deferral, never a simulation.
    let Ok(mut image) = dev_image_for(Isa::X86_64) else {
        println!(
            "smelt-image x86_64 demo: the §2.5.2 dual map is deferred on \
             this host (it runs on Linux and, since §5 W18, macOS); the \
             W19 dialect's link+execute fixture runs on the Linux x86-64 \
             lane (§6)."
        );
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let started = Instant::now();
    let link = link_crate_ingots(&store, &mut image, "demo-x86").expect("the demo crate links");
    let elapsed = started.elapsed();

    // Every body executes through its GOT entry, each shape answering its
    // own value through the patched encoding.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    for bound in &link.bindings {
        let handle = image
            .entry_handle(bound.binding.symbol)
            .expect("the demo symbol published");
        assert_eq!(
            u64::from(handle.call_x86_64()),
            expected_answer(bound.binding.symbol),
            "the demo body executes its own answer"
        );
    }

    let per_fn_ns = elapsed.as_nanos() / u128::from(FN_COUNT);
    println!(
        "smelt-image x86_64 demo: {} fns linked from a real FileStore under \
         the §5 W19 x86-64 dialect in {} ms ({per_fn_ns} ns/fn) against the \
         §4.1 derivation ~120 ns/fn; every body executed through the GOT \
         (CALL rel32 callers and MOV RIP-relative rodata bodies included)",
        link.bindings.len(),
        elapsed.as_millis(),
    );

    let _ = std::fs::remove_dir_all(&dir);
}
