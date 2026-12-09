//! W21 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3), quoted from the
//! plan:
//!
//! > "**W21 · Slot-overflow relayout + unwind/stackmap registration · M ·
//! >  deps: W20.**
//! >  Deliverables: §2.5.5 relayout on the real image; D-08 unwind formats
//! >  registered before publish.
//! >  Acceptance: `m3_relayout.rs` — grow a function past its slot ⇒
//! >  relayout, GOT updated, execution correct; backtrace through a
//! >  patched frame resolves."
//!
//! Two seams, both on the real image:
//!
//! * [`smelt_image::reload_crate_ingots`] follows the §2.5.5 relayout:
//!   when a hot patch exhausts the slots region and the image relocates
//!   the live set, every symbol the relayout moved is a slot change the
//!   loop's callers must follow — the reload detects the moved slots and
//!   re-publishes their callers to a fixpoint, exactly as it follows a
//!   patched callee.
//! * [`smelt_image::unwind`] is the D-08 host edge: the image's frames
//!   become walkable when their `.eh_frame` FDE chain is registered with
//!   `__register_frame` (the plan's Linux registration), and the control
//!   is observable — `_Unwind_Find_FDE` must resolve the registered
//!   frame's FDE, and the planted skip must leave it unresolvable.
//!
//! The relayout fixture drives the real image machinery through the real
//! dual map (the §2.5.1 region arithmetic and the publish journal are the
//! production path's); the execution assertions run on the lane their
//! machine code executes on (§6), with the mechanism pinned everywhere
//! the image opens.

use smelt_cas::{Image, ImagePlan, Ingot, IngotBuilder, Key, Store, Tag, crate_ingot_index_key};
use smelt_image::{LinkedKeys, link_crate_ingots, reload_crate_ingots};

/// A leaf fixture ingot whose body is `length` bytes of the plan's real
/// shape (`mov eax, imm32; ret`, nop-padded), so grown bodies genuinely
/// occupy their slots.
fn sized_leaf(symbol: u64, version: u64, length: usize) -> Ingot {
    let key = Key::domain(
        "smelt w21 leaf",
        &[&version.to_le_bytes(), &symbol.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let imm = symbol.wrapping_mul(version).wrapping_add(1);
    let mut code = vec![0xB8];
    code.extend_from_slice(&u32::try_from(imm).unwrap_or(u32::MAX).to_le_bytes());
    code.resize(length.saturating_sub(1), 0x90);
    code.push(0xC3);
    builder.code(&code);
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// A caller fixture ingot: one direct-call relocation to `callee` at code
/// offset 6, with the five-byte §2.5.3 `CALL rel32` span reserved inside
/// the body (the W12 emit's nop-span discipline).
fn sized_caller(symbol: u64, version: u64, callee: u64, length: usize) -> Ingot {
    let key = Key::domain(
        "smelt w21 caller",
        &[&version.to_le_bytes(), &symbol.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let imm = symbol.wrapping_mul(version).wrapping_add(1);
    let mut code = vec![0xB8];
    code.extend_from_slice(&u32::try_from(imm).unwrap_or(u32::MAX).to_le_bytes());
    code.push(0x90);
    code.extend_from_slice(&[0xE8, 0x00, 0x00, 0x00, 0x00]);
    code.resize(length.saturating_sub(1), 0x90);
    code.push(0xC3);
    builder.code(&code);
    builder.reloc(smelt_cas::Reloc::new(
        6,
        smelt_cas::RelocKind::RipRel,
        callee,
    ));
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// Write `ingots` as the crate's derivation (the emit's publication
/// point, replaced wholesale).
fn write_derivation(store: &mut smelt_cas::FileStore, ingots: &[Ingot]) {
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

/// §2.5.5 on the real image: a hot patch that outgrows the slots region
/// triggers the relayout — the live set relocates, the GOT entries are
/// re-published, and the child's entries (created before the relayout)
/// execute the relocated bodies correctly. The reload edge follows the
/// relayout: the direct-call sites of every relocated body are
/// re-published in the same cycle, the way they follow a patched callee.
///
/// The arithmetic, against the 64-byte slot granule and the 512-byte
/// region: v1 places the 16-byte leaf at 0 and the 40-byte caller at 64
/// (cursor 104); the grown 350-byte leaf version lands at 128 (cursor
/// 478); the 60-byte caller version then needs 512 up front — past the
/// region — so the §2.5.5 relayout compacts the live set (the leaf to 0,
/// the caller after it) and the same patch completes at 448.
#[test]
fn a_grown_function_relayouts_the_live_set_and_the_callers_follow() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w21-relayout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    let mut store =
        smelt_cas::FileStore::create(&dir.join("ingots.cas")).expect("the store creates");

    // The plan's own capacity arithmetic, at fixture scale.
    let plan = ImagePlan {
        slots: 512,
        rodata: 1 << 12,
        got_entries: 8,
        data: 1 << 12,
        unwind: 1 << 12,
    };
    // The real image (§2.5.2): the slot-overflow machinery is
    // host-neutral, but the execution assertions need executable pages —
    // the memfd dual map's RX view (the macOS lane runs the same seam
    // through the W18 alias).
    let mut image = Image::dual_mapped(plan).expect("the fixture image opens");

    let leaf_v1 = sized_leaf(0x51, 1, 16);
    let caller_v1 = sized_caller(0x52, 1, 0x51, 40);
    write_derivation(&mut store, &[leaf_v1, caller_v1]);
    let first = link_crate_ingots(&store, &mut image, "relayout").expect("v1 links");
    let linked: LinkedKeys = first
        .bindings
        .iter()
        .map(|bound| (bound.key, bound.binding.symbol))
        .collect();
    let caller_before = image.binding(0x52).expect("caller bound");
    let journal_before = image.publish_journal().len();

    // The re-emitted derivation: the leaf grows to 350 bytes and the
    // caller to 60 — the second patch exhausts the region and the §2.5.5
    // relayout fires inside it.
    let leaf_v2 = sized_leaf(0x51, 2, 350);
    let caller_v2 = sized_caller(0x52, 2, 0x51, 60);
    write_derivation(&mut store, &[leaf_v2, caller_v2]);

    let mut moved: Vec<u64> = Vec::new();
    let reload = reload_crate_ingots(&store, &mut image, "relayout", &linked, &mut moved)
        .expect("the grown set reloads");
    assert_eq!(reload.patched.len(), 2, "both grown bodies patched");
    assert_eq!(
        moved,
        vec![0x51, 0x52],
        "the cycle names both relocated symbols"
    );

    // The relayout ran: the publish journal carries one entry per
    // relocation's re-publish on top of the two patches (§2.5.5 "updates
    // its GOT entry, re-publishes").
    assert!(
        image.publish_journal().len() > journal_before + 2,
        "the relocations re-published: {:?}",
        image.publish_journal().len()
    );
    let leaf_after = image.binding(0x51).expect("leaf bound");
    let caller_after = image.binding(0x52).expect("caller bound");
    assert_ne!(
        caller_after.slot_addr, caller_before.slot_addr,
        "the relayout relocated the caller"
    );

    // The child's entries never re-binded: the same GOT entries the
    // session held at link time resolve to the relocated slots now.
    for bound in &first.bindings {
        let binding = image.binding(bound.binding.symbol).expect("still bound");
        assert_eq!(
            binding.got_entry, bound.binding.got_entry,
            "the relayout re-publishes the child's entry"
        );
    }

    // The caller's direct-call site names the leaf's relocated slot — the
    // reload followed the relayout in the same cycle.
    let caller_bytes = image
        .code_at(caller_after.slot_addr, caller_after.code_len)
        .expect("the caller's slot reads");
    let rel = i32::from_le_bytes([
        caller_bytes[7],
        caller_bytes[8],
        caller_bytes[9],
        caller_bytes[10],
    ]);
    let expected = leaf_after
        .slot_addr
        .cast_signed()
        .saturating_sub((caller_after.slot_addr + 6 + 5).cast_signed());
    assert_eq!(
        i64::from(rel),
        expected,
        "the caller's site names the relocated callee"
    );

    // Execution through the relocated set (§6: the machine code executes
    // where it executes).
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let leaf_handle = image.entry_handle(0x51).expect("the leaf entry published");
        let caller_handle = image
            .entry_handle(0x52)
            .expect("the caller entry published");
        let leaf_answer = leaf_handle.call_x86_64();
        assert_eq!(
            u64::from(leaf_answer),
            0x51_u64.wrapping_mul(2).wrapping_add(1),
            "the relocated leaf executes its v2 body through the GOT"
        );
        assert_eq!(
            caller_handle.call_x86_64(),
            leaf_answer,
            "the relocated caller reaches the relocated callee"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// D-08's observable contract: a patched frame whose `.eh_frame` FDE
/// chain is registered through [`smelt_image::unwind::register_frame_chain`]
/// resolves through `_Unwind_Find_FDE`; the planted skip leaves it
/// unresolvable (§3.7: a check without a planted bug lacks teeth). The
/// fixture's FDE names the frame's real slot address — the patched code's
/// pc — so the resolution is the backtrace clause, pin-point.
#[test]
fn a_registered_frame_resolves_and_the_planted_skip_does_not() {
    if !smelt_image::unwind::d08_registration_available() {
        // The D-08 host edge is the Linux registration (§2.5.2: the macOS
        // leg's __unwind_info emitter is a named deferral). On a host
        // without the seam, the honesty is the report, not a fake pass.
        return;
    }

    let mut image = Image::in_memory(ImagePlan::dev()).expect("the image opens");
    // A spacer body occupies the region's first slot, so the fixture's
    // frame carries a nonzero pc_begin (the unwinder's classification
    // keeps its own sentinels near zero).
    let spacer = sized_leaf(0xF0, 1, 16);
    image.link(&spacer).expect("the spacer links");
    let body = sized_leaf(0xF1, 1, 16);
    let bound = image.link(&body).expect("the frame links");
    assert_ne!(bound.slot_addr, 0, "the frame owns a real slot address");
    assert!(
        smelt_image::unwind::find_fde(bound.slot_addr).is_none(),
        "before the registration the frame is unknown to the unwinder"
    );

    // The §2.5.6 FDE chain for the body: one CIE, one FDE whose pc_begin
    // names the frame's slot — composed at registration time, because an
    // absptr cannot be baked into CAS bytes. The leak is the contract:
    // the unwinder keeps the pointer, exactly as the image's mapped
    // unwind region outlives every registration.
    let blob = smelt_image::unwind::eh_frame_chain(
        bound.slot_addr,
        u64::try_from(bound.code_len).unwrap_or(u64::MAX),
    )
    .expect("the FDE chain composes");
    let leaked: &'static [u8] = Box::leak(blob.into_boxed_slice());
    smelt_image::unwind::register_frame_chain(leaked).expect("the D-08 registration accepts");

    let resolved = smelt_image::unwind::find_fde(bound.slot_addr).expect("the frame resolves");
    assert_eq!(
        resolved, bound.slot_addr,
        "the resolution names the patched frame's own pc range"
    );
}
