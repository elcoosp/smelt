//! W20's image-side reload edge (`docs/ARCHITECTURE.md` §5, Phase P3):
//! the hot-patch loop's "image" step. The plan assigns the loop the
//! `watch→driver→codegen→image hot-patch` chain; the image crate owns the
//! real CAS→image edges (the W16 link), so the reload step lives here
//! beside it:
//!
//! > "Deliverables: … watch→driver→codegen→image hot-patch loop; running
//! >  child sees new code without restart."
//!
//! [`smelt_image::reload_crate_ingots`] re-probes a crate's
//! `Tag::IngotIndex` after a rebuild and partitions the re-emitted set —
//! keys this session never saw *and* unbound symbols link (§2.5.6); keys
//! this session saw bound to a symbol whose record moved to a new §2.4.2
//! compile key hot-patch through the symbol's existing GOT entry
//! (§2.5.4's one release store — the child never re-binds); records
//! re-served under their original key are unchanged and skipped — except
//! when they call a callee this cycle moved, which the reload
//! re-publishes against the new slots. Every record is fetched and
//! vouched before anything mutates (INV-01: the set is complete or
//! nothing happens).

use std::collections::HashMap;

use smelt_cas::{Image, ImagePlan, IngotBuilder, Key, Store};
use smelt_image::{LinkedKeys, dev_image, link_crate_ingots, reload_crate_ingots};

/// A leaf fixture ingot: the §2.5.6 record whose body carries the version
/// byte in its first code byte, so a changed body is observable in the
/// slot bytes without executing machine code (host-neutral).
fn leaf_ingot(symbol: u64, version: u8, key_domain: &str) -> (Key, smelt_cas::Ingot) {
    let key = Key::domain(key_domain, &[&[version], &symbol.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&[version, 0xC3]);
    builder.rodata(&symbol.to_le_bytes());
    let ingot = builder.finish().expect("the fixture ingot builds");
    (key, ingot)
}

/// A caller fixture ingot: the same versioned body carrying one code-control
/// relocation to `callee` — the shape the W12 emit gives every calling body
/// (the W16 acceptance's `doubled` carries one `RipRel` to `anchor`). The
/// span the patch writes (the x86-64 `CALL rel32`, five bytes) fits the
/// body's reserved span on either dialect.
fn caller_ingot(
    symbol: u64,
    version: u8,
    callee: u64,
    key_domain: &str,
) -> (Key, smelt_cas::Ingot) {
    let key = Key::domain(key_domain, &[&[version], &symbol.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&[version, 0xB8, 0x00, 0x00, 0x00, 0x00, 0xC3, 0x90]);
    builder.reloc(smelt_cas::Reloc::new(
        1,
        smelt_cas::RelocKind::RipRel,
        callee,
    ));
    builder.rodata(&symbol.to_le_bytes());
    let ingot = builder.finish().expect("the caller ingot builds");
    (key, ingot)
}

/// Write `ingots` as a crate's emitted set the way the W12 emit does: one
/// `Tag::Ingot` record per compile key plus the crate's `Tag::IngotIndex`.
fn write_crate_store(
    store: &mut smelt_cas::FileStore,
    name: &str,
    ingots: &[(Key, smelt_cas::Ingot)],
) {
    for (key, ingot) in ingots {
        store
            .insert(*key, smelt_cas::Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the ingot record inserts");
    }
    let index = smelt_cas::CrateIngotIndex::new(ingots.iter().map(|(key, _)| *key).collect());
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key(name),
            smelt_cas::Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
}

/// The reload partition: new symbols link, changed bodies hot-patch in
/// place (the GOT entry survives), and a caller whose callee moved
/// re-publishes against the callee's new slot.
#[test]
fn reload_links_new_patches_changed_and_skips_unchanged() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w20-reload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    let mut store =
        smelt_cas::FileStore::create(&dir.join("ingots.cas")).expect("the store creates");

    let (key_a1, anchor_v1) = leaf_ingot(0xA110, 1, "smelt w20 anchor");
    let (key_call, doubled_v1) = caller_ingot(0xD012, 1, 0xA110, "smelt w20 doubled");
    write_crate_store(
        &mut store,
        "reloaded",
        &[(key_a1, anchor_v1), (key_call, doubled_v1)],
    );

    let mut image = dev_image().expect("the dev image opens");
    let first = link_crate_ingots(&store, &mut image, "reloaded").expect("v1 links");
    assert_eq!(first.bindings.len(), 2, "both v1 records bound");
    assert!(
        first.bindings[1].cross_function,
        "doubled carries the code-control relocation"
    );
    let linked: LinkedKeys = first
        .bindings
        .iter()
        .map(|bound| (bound.key, bound.binding.symbol))
        .collect();
    let anchor_slot = image.binding(0xA110).expect("anchor bound").slot_addr;
    let doubled_slot = image.binding(0xD012).expect("doubled bound").slot_addr;

    // The rebuild's re-emitted set: anchor's body changed (new compile key,
    // same stable symbol); doubled's key is re-served unchanged — but it
    // calls the moved callee, so the reload re-publishes it against the
    // new slot.
    let (key_a2, anchor_v2) = leaf_ingot(0xA110, 2, "smelt w20 anchor");
    let (key_join, newcomer) = leaf_ingot(0xE014, 1, "smelt w20 newcomer");
    write_v2_derivation(
        &mut store,
        &[(key_a2, anchor_v2), (key_join, newcomer)],
        key_call,
    );

    let mut moved: Vec<u64> = Vec::new();
    let reload = reload_crate_ingots(&store, &mut image, "reloaded", &linked, &mut moved)
        .expect("the reload partitions");
    assert_eq!(reload.patched.len(), 1, "anchor's changed body patches");
    assert_eq!(reload.patched[0].binding.symbol, 0xA110);
    assert_eq!(reload.linked.len(), 1, "the newcomer links");
    assert_eq!(reload.linked[0].binding.symbol, 0xE014);
    assert_eq!(reload.republished.len(), 1, "the caller re-publishes");
    assert_eq!(reload.republished[0].binding.symbol, 0xD012);
    assert_eq!(reload.unchanged, 0, "every known key moved or re-published");

    // The patch kept the child's GOT entry and moved the slot; the caller's
    // site was re-patched against the callee's new slot.
    let anchor_after = image.binding(0xA110).expect("anchor still bound");
    assert_eq!(
        anchor_after.got_entry,
        first
            .bindings
            .iter()
            .find(|bound| bound.binding.symbol == 0xA110)
            .expect("anchor was in v1")
            .binding
            .got_entry,
        "the hot patch republishes the child's entry"
    );
    assert_ne!(anchor_after.slot_addr, anchor_slot, "a fresh slot");
    let bytes = image
        .code_at(anchor_after.slot_addr, anchor_after.code_len)
        .expect("the new slot reads");
    assert_eq!(bytes[0], 2, "the image serves the edited body's bytes");
    let doubled_after = image.binding(0xD012).expect("doubled still bound");
    assert_ne!(
        doubled_after.slot_addr, doubled_slot,
        "the caller re-publishes into a fresh slot"
    );
    let caller_bytes = image
        .code_at(doubled_after.slot_addr, doubled_after.code_len)
        .expect("the caller's slot reads");
    assert_eq!(
        caller_bytes[1..6],
        x86_call_bytes(doubled_after.slot_addr + 1, anchor_after.slot_addr),
        "the caller's site names the callee's new slot"
    );

    // A second pass over the same store: everything is re-served under
    // keys the session now knows and no callee moved — nothing to do.
    let linked_now: LinkedKeys = linked
        .into_iter()
        .chain(reload.linked.iter().map(|b| (b.key, b.binding.symbol)))
        .chain(reload.patched.iter().map(|b| (b.key, b.binding.symbol)))
        .collect();
    let mut quiet_moved: Vec<u64> = Vec::new();
    let quiet = reload_crate_ingots(
        &store,
        &mut image,
        "reloaded",
        &linked_now,
        &mut quiet_moved,
    )
    .expect("the second reload partitions");
    assert_eq!(
        quiet.unchanged, 3,
        "anchor v2, doubled, and the newcomer are now known keys"
    );
    assert!(
        quiet.patched.is_empty() && quiet.linked.is_empty() && quiet.republished.is_empty(),
        "a clean store re-serves without touching the image"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Write the re-emitted derivation: `records` as the fresh bodies plus
/// `re_served` — the unchanged caller's key, re-served under its original
/// record — and the replaced index naming the whole set.
fn write_v2_derivation(
    store: &mut smelt_cas::FileStore,
    records: &[(Key, smelt_cas::Ingot)],
    re_served: Key,
) {
    let (_, doubled_record) = caller_ingot(0xD012, 1, 0xA110, "smelt w20 doubled");
    store
        .insert(
            re_served,
            smelt_cas::Tag::Ingot.pack(false),
            &doubled_record.to_bytes(),
        )
        .expect("the unchanged record re-serves");
    write_crate_store(store, "reloaded", records);
    let index = smelt_cas::CrateIngotIndex::new(vec![records[0].0, re_served, records[1].0]);
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key("reloaded"),
            smelt_cas::Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
}

/// INV-01 at the reload edge: a re-emitted set that does not vouch — a
/// missing record, a wrong tag, a header key that disagrees with the key
/// it is stored under — mutates nothing. The image keeps its old binding
/// and the reload reports the violation.
#[test]
fn an_unvouched_reemission_mutates_nothing() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w20-vouch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    let mut store =
        smelt_cas::FileStore::create(&dir.join("ingots.cas")).expect("the store creates");

    let (key_a1, anchor_v1) = leaf_ingot(0xB222, 1, "smelt w20 vouch");
    write_crate_store(&mut store, "vouched", &[(key_a1, anchor_v1)]);
    let mut image = Image::in_memory(ImagePlan::dev()).expect("the RAM image opens");
    let first = link_crate_ingots(&store, &mut image, "vouched").expect("v1 links");
    let linked: LinkedKeys =
        HashMap::from([(first.bindings[0].key, first.bindings[0].binding.symbol)]);

    // The re-emitted index names two records; the store only holds one —
    // a half-served derivation is INV-01's missing input, never a shorter
    // image.
    let (_, anchor_v2) = leaf_ingot(0xB222, 2, "smelt w20 vouch");
    let phantom = phantom_key();
    store
        .insert(
            key_a1,
            smelt_cas::Tag::Ingot.pack(false),
            &anchor_v2.to_bytes(),
        )
        .expect("the v2 record inserts at its own key");
    let index = smelt_cas::CrateIngotIndex::new(vec![key_a1, phantom]);
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key("vouched"),
            smelt_cas::Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");

    let mut refused_moved: Vec<u64> = Vec::new();
    let outcome = reload_crate_ingots(&store, &mut image, "vouched", &linked, &mut refused_moved);
    let error = outcome.expect_err("the half-served index refuses");
    assert!(
        matches!(error, smelt_image::LinkError::Integrity(_)),
        "the missing record is an integrity violation: {error}"
    );
    // Nothing mutated: the v1 binding survives untouched.
    let binding = image.binding(0xB222).expect("the v1 binding survives");
    assert_eq!(
        binding.slot_addr, first.bindings[0].binding.slot_addr,
        "a refused reload never touches the image"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The phantom record's key: deterministic, never written.
fn phantom_key() -> Key {
    Key::domain("smelt w20 vouch", &[&[9], &0xB223_u64.to_le_bytes()])
}

/// The five `CALL rel32` bytes the §2.5.3 x86-64 dialect patches for a
/// direct call from `site` (the relocation's absolute slot-space address,
/// slot base + code offset) to `target` — the bytes the re-patched
/// caller's reserved span must hold. Spelled locally so the assertion does
/// not depend on the patcher's own code path.
fn x86_call_bytes(site: u64, target: u64) -> [u8; 5] {
    let rel = target
        .cast_signed()
        .checked_sub(site.cast_signed() + 5)
        .and_then(|delta| i32::try_from(delta).ok())
        .expect("the fixture's call fits rel32");
    let mut bytes = [0_u8; 5];
    bytes[0] = 0xE8;
    bytes[1..].copy_from_slice(&rel.to_le_bytes());
    bytes
}
