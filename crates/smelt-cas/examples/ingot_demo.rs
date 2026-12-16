//! `ingot` record demo: build an ingot from a codegen fragment, store it in the
//! CAS under its compile key, reopen it, and print the relocation the runtime
//! would patch.
//!
//! Mirrors §2.5.6 "Emit `IngotHeader + code + Reloc[] + rodata + unwind +
//! stackmap` into the CAS" and §2.5.3 "Relocation patching — exact encodings":
//! the codegen backend emits an ingot keyed by the compile identity, and the
//! runtime reopens it byte-identical and walks the reloc table to patch the RW
//! view.

use smelt_cas::{
    CompileId, Ingot, IngotBuilder, MemoryStore, Panic, Producer, Reloc, RelocKind, Store, Tag,
    Target, Tier, aarch64, compile_key,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A throwaway compile identity; the real one is the normalized-MIR hash.
    let id = CompileId::from_bytes([0xAB; 32]);
    let key = compile_key(
        &id,
        Tier::Dev,
        Target::AppleSilicon,
        Panic::Unwind,
        Producer::new(1),
    );

    // A tiny AArch64 code fragment: BR X16 (an indirect tail-call through the
    // GOT) followed by a NOP. The BR X16 reloc is the GOT-indirect call site the
    // runtime patches when the callee's code moves.
    let pc = 0x4000_0000_u64;
    let br_x16 = aarch64::br(16);
    let code = br_x16.to_le_bytes();
    let mut builder = IngotBuilder::new(key);
    builder.symbol(0x1);
    builder.code(&code);
    builder.rodata(b"smelt");
    builder.reloc(Reloc::new(0, RelocKind::AdrpLdrGot, 0x00C0_FFEE));
    let ingot = builder.finish()?;

    println!(
        "ingot: {} code bytes, {} reloc, {} rodata bytes",
        ingot.header().code_len,
        ingot.header().reloc_count,
        ingot.header().rodata_len
    );
    println!("  code @ pc={pc:#x}: BR X16 = {br_x16:#010x}");

    // Store the ingot in the CAS under its compile key, then reopen it.
    let bytes = ingot.to_bytes();
    let mut store = MemoryStore::new();
    store.insert(key, Tag::Ingot.pack(false), &bytes)?;
    let generation = store.commit()?;
    println!("committed ingot as generation {generation} under key {key}");

    let fetched = store.get(&key)?.expect("ingot must reopen");
    let reopened = Ingot::from_bytes(&fetched.1)?;
    assert_eq!(reopened, ingot, "the ingot must reopen byte-identical");
    println!(
        "reopened {} code bytes with {} reloc ({:?})",
        reopened.code().len(),
        reopened.relocs().len(),
        reopened.relocs()[0].kind_enum()
    );
    Ok(())
}
