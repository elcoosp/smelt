//! W58 core pins (§5 W58 — per-function backend mixing): the mixed-emit
//! record's deterministic wire format and the image's pending-extern
//! reserve seam the mixed link rides.

use smelt_cas::{
    Image, ImagePlan, IngotBuilder, Key, MixedEmitRecord, RefusedBody, Reloc, RelocKind, Tag,
    mixed_emit_key,
};

fn key(seed: u8) -> Key {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    Key::from_bytes(raw)
}

#[test]
fn the_mixed_emit_record_round_trips_in_symbol_order() {
    let record = MixedEmitRecord::new(
        *key(7).as_bytes(),
        2,
        vec![
            RefusedBody {
                symbol: 0xBB,
                reason: "a loop back edge needs a phi node".to_owned(),
            },
            RefusedBody {
                symbol: 0xAA,
                reason: "inline asm is outside the subset".to_owned(),
            },
        ],
    );
    assert_eq!(
        record
            .refused()
            .iter()
            .map(|body| body.symbol)
            .collect::<Vec<_>>(),
        vec![0xAA, 0xBB],
        "the refused bodies sort by symbol (INV-03)"
    );
    let wire = record.encode().expect("the record encodes");
    let decoded = MixedEmitRecord::decode(&wire).expect("the record decodes");
    assert_eq!(decoded, record, "the wire round-trips");
    assert_eq!(decoded.identity(), *key(7).as_bytes());
    assert_eq!(decoded.covered(), 2);
    assert_eq!(decoded.refused(), record.refused());
}

#[test]
fn a_foreign_or_torn_mixed_emit_record_is_refused() {
    let record = MixedEmitRecord::new([1_u8; 32], 1, vec![]);
    let wire = record.encode().expect("the record encodes");
    assert!(MixedEmitRecord::decode(&wire[..wire.len() - 1]).is_err());
    let mut foreign = wire.clone();
    foreign[0] = b'X';
    assert!(MixedEmitRecord::decode(&foreign).is_err());
    let mut wrong_version = wire.clone();
    wrong_version[4] = 9;
    assert!(MixedEmitRecord::decode(&wrong_version).is_err());
    assert!(
        matches!(
            Tag::unpack(Tag::MixedEmit.pack(false)),
            Some((Tag::MixedEmit, false))
        ),
        "the mixed-emit tag round-trips"
    );
    assert_eq!(
        Tag::unpack(Tag::MixedEmit.pack(false)).map(|(tag, _)| tag.code()),
        Some(21),
        "the mixed-emit tag takes the next free discriminant"
    );
    assert_ne!(mixed_emit_key("liba"), mixed_emit_key("libb"));
}

#[test]
fn a_pending_extern_target_is_reserved_so_the_link_publishes_through_the_got() {
    // A forged body whose call site names an unbound symbol: the mixed
    // reserve turns the missing binding into a pending GOT entry, so the
    // link succeeds and the entry waits for the LLVM tier's address.
    let plan = ImagePlan {
        slots: 4096,
        rodata: 1024,
        got_entries: 16,
        data: 64,
        unwind: 512,
    };
    let mut image = Image::in_memory(plan).expect("the in-memory image opens");
    let mut builder = IngotBuilder::new(key(3));
    builder.symbol(0x11);
    builder.code(&[0_u8; 12]);
    builder.reloc(Reloc::new(0, RelocKind::GotIndirectCall, 0xDEAD));
    let ingot = builder.finish().expect("the forged ingot builds");

    let reserved = image
        .reserve_extern_targets(&ingot)
        .expect("the unbound call target reserves");
    assert_eq!(
        reserved,
        vec![0xDEAD],
        "the unbound call target is reserved"
    );
    let binding = image
        .link(&ingot)
        .expect("the body links against the pending entry");
    assert_eq!(binding.symbol, 0x11);
    // The reserve is idempotent and the second call reports nothing new.
    assert_eq!(
        image
            .reserve_extern_targets(&ingot)
            .expect("the reserve is idempotent"),
        Vec::<u64>::new()
    );
    // The executor's bind publishes the LLVM-tier address to the entry.
    let bound = image
        .bind_extern(0xDEAD, 0x1234_5678)
        .expect("the pending extern binds");
    assert_eq!(bound.slot_addr, 0x1234_5678);
    assert_eq!(
        image
            .binding(0xDEAD)
            .expect("the binding is live")
            .slot_addr,
        0x1234_5678
    );
}

#[test]
fn a_rodata_relocation_never_reserves_an_extern() {
    // A rodata pointer's target is an offset, not a symbol: the mixed
    // reserve must leave it alone, so the link still reports the honest
    // NotFound for a genuinely missing symbol binding.
    let plan = ImagePlan {
        slots: 4096,
        rodata: 1024,
        got_entries: 16,
        data: 64,
        unwind: 512,
    };
    let mut builder = IngotBuilder::new(key(4));
    builder.symbol(0x22);
    builder.code(&[0_u8; 12]);
    builder.rodata(b"bytes");
    builder.reloc(Reloc::new(4, RelocKind::RodataPtr, 0));
    let ingot = builder.finish().expect("the forged ingot builds");
    let mut image = Image::in_memory(plan).expect("the in-memory image opens");
    assert!(
        image
            .reserve_extern_targets(&ingot)
            .expect("the non-call reloc is skipped")
            .is_empty(),
        "a rodata pointer never reserves an extern symbol"
    );
}
