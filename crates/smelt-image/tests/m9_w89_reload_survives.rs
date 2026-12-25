//! W89 acceptance: the hot-reload loop survives a failed patch.
//!
//! A reload outcome is recorded per crate — patched, or failed with the
//! error kind and reason the patch returned. A failed reload leaves the
//! running image on its previous version (the W74/W78 per-patch atomicity
//! guarantee), so the loop continues to the next save and a later good
//! reload still lands. No failure is swallowed: the outcome names the
//! error kind and carries the `LinkError` for a caller that wants it.

#![cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]

use std::path::PathBuf;

use smelt_cas::{
    CrateIngotIndex, EntryHandle, FileStore, Ingot, IngotBuilder, Isa, Key, Reloc, RelocKind,
    Store, Tag, crate_ingot_index_key,
};
use smelt_image::{
    LinkError, LinkedKeys, ReloadFailureKind, dev_image_for, host_isa, link_crate_ingots,
    reload_crate_ingots_outcome,
};

/// The one long-lived symbol every version replaces.
const SYMBOL: u64 = 0x8901;
/// The second operand every version adds.
const SALT: u64 = 0x0A11;
/// A symbol no image ever binds, for the failing patch's relocation.
const ABSENT: u64 = 0xDEAD_BEEF;
/// The crate name every index is published under.
const CRATE: &str = "hot";

/// A real executable body for `isa`: return `a + b + version`.
fn version_body(isa: Isa, version: u64) -> Vec<u8> {
    let version_word = u32::try_from(version).expect("the version fits the encoding's immediate");
    match isa {
        Isa::Aarch64 => {
            let mut body = Vec::with_capacity(12);
            body.extend_from_slice(&0x8B01_0000_u32.to_le_bytes()); // add x0, x0, x1
            body.extend_from_slice(&(0x9100_0000_u32 | (version_word << 10)).to_le_bytes());
            body.extend_from_slice(&0xD65F_03C0_u32.to_le_bytes()); // ret
            body
        }
        Isa::X86_64 => {
            let imm8 = u8::try_from(version_word).expect("the version fits the imm8 encoding");
            vec![
                0x48, 0x8D, 0x04, 0x37, // lea rax, [rdi + rsi]
                0x48, 0x83, 0xC0, imm8, // add rax, imm8
                0xC3, // ret
            ]
        }
    }
}

/// A good version ingot whose body is `a + b + version`.
fn version_ingot(isa: Isa, version: u64) -> (Key, Ingot) {
    let key = Key::domain(
        "smelt image w89 reload survives",
        &[&SYMBOL.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&version_body(isa, version));
    (key, builder.finish().expect("the version ingot builds"))
}

/// A planted bad ingot: valid code, but a relocation names a symbol no
/// image binds, so the patch cannot publish.
fn bad_ingot(isa: Isa, version: u64) -> (Key, Ingot) {
    let key = Key::domain(
        "smelt image w89 reload survives bad",
        &[&SYMBOL.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&version_body(isa, version));
    builder.reloc(Reloc::new(0, RelocKind::GotIndirectCall, ABSENT));
    (key, builder.finish().expect("the bad ingot builds"))
}

/// Execute the published version with the two arriving words.
fn call(handle: &EntryHandle, a: u64, b: u64, isa: Isa) -> u64 {
    match isa {
        Isa::Aarch64 => handle.call_aarch64_words(a, b),
        Isa::X86_64 => handle.call_x86_64_words(a, b),
    }
}

/// A scratch directory per test.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w89-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// Publish one record and the crate's replaced index naming `keys`.
fn publish(store: &mut FileStore, records: &[(Key, Ingot)], keys: &[Key]) {
    for (key, ingot) in records {
        store
            .insert(*key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the ingot record inserts");
    }
    let index = CrateIngotIndex::new(keys.to_vec());
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            crate_ingot_index_key(CRATE),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
}

/// Cold-link the fixture's first version and return the session's image,
/// its long-lived handle, and the keys the session already linked.
fn cold_session(
    isa: Isa,
    store: &mut FileStore,
) -> (smelt_cas::Image, EntryHandle, LinkedKeys, Key) {
    let (key_v1, ingot_v1) = version_ingot(isa, 1);
    publish(store, &[(key_v1, ingot_v1)], &[key_v1]);
    let mut image = dev_image_for(isa).expect("the §2.5.1 dev image opens");
    let first = link_crate_ingots(store, &mut image, CRATE).expect("v1 links");
    let handle = image
        .entry_handle(SYMBOL)
        .expect("the GOT entry publishes v1");
    let linked: LinkedKeys = first
        .bindings
        .iter()
        .map(|bound| (bound.key, bound.binding.symbol))
        .collect();
    (image, handle, linked, key_v1)
}

/// A good reload patches the changed body and reports `patched`.
#[test]
fn a_good_reload_patches_and_reports_patched() {
    let isa = host_isa();
    let dir = scratch("good");
    let mut store = FileStore::create(&dir.join("ingots.cas")).expect("the store creates");
    let (mut image, handle, linked, _) = cold_session(isa, &mut store);
    let state = 0x1000_u64;
    assert_eq!(call(&handle, state, SALT, isa), state + SALT + 1);

    let (key_v2, ingot_v2) = version_ingot(isa, 2);
    publish(&mut store, &[(key_v2, ingot_v2)], &[key_v2]);
    let mut moved: Vec<u64> = Vec::new();
    let outcome = reload_crate_ingots_outcome(&store, &mut image, CRATE, &linked, &mut moved);

    assert_eq!(outcome.crate_name, CRATE);
    assert!(outcome.is_patched(), "the good reload is a patched outcome");
    assert_eq!(outcome.failure_kind(), None);
    assert!(outcome.error().is_none());
    assert!(
        outcome.to_string().contains("patched"),
        "the outcome row names the patched case: {outcome}"
    );
    let reload = outcome.into_result().expect("the good reload lands");
    assert_eq!(reload.patched.len(), 1, "the changed body patches");
    assert_eq!(reload.patched[0].binding.symbol, SYMBOL);
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 2,
        "the running image executes the patched body"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A reload with a planted bad ingot reports `failed-with-reason` naming
/// the error kind, and the running image still executes the previous
/// version from its original address.
#[test]
fn a_failed_reload_reports_the_error_kind_and_keeps_the_previous_version() {
    let isa = host_isa();
    let dir = scratch("bad-patch");
    let mut store = FileStore::create(&dir.join("ingots.cas")).expect("the store creates");
    let (mut image, handle, mut linked, _) = cold_session(isa, &mut store);
    let state = 0x2000_u64;

    // First land a good version so the failed patch has a previous version
    // it must preserve.
    let (key_v2, ingot_v2) = version_ingot(isa, 2);
    publish(&mut store, &[(key_v2, ingot_v2)], &[key_v2]);
    let mut moved: Vec<u64> = Vec::new();
    let good = reload_crate_ingots_outcome(&store, &mut image, CRATE, &linked, &mut moved);
    let reload = good.into_result().expect("the good reload lands");
    linked.extend(
        reload
            .patched
            .iter()
            .map(|entry| (entry.key, entry.binding.symbol)),
    );
    let before = image.binding(SYMBOL).expect("bound");
    let before_entry = image.entry(SYMBOL).expect("the entry reads");
    assert_eq!(call(&handle, state, SALT, isa), state + SALT + 2);

    // Plant the bad ingot: its relocation names an unbound symbol.
    let (key_bad, ingot_bad) = bad_ingot(isa, 3);
    publish(&mut store, &[(key_bad, ingot_bad)], &[key_bad]);
    let mut bad_moved: Vec<u64> = Vec::new();
    let outcome = reload_crate_ingots_outcome(&store, &mut image, CRATE, &linked, &mut bad_moved);

    assert!(!outcome.is_patched(), "the bad reload is not patched");
    assert_eq!(
        outcome.failure_kind(),
        Some(ReloadFailureKind::Store),
        "the outcome names the error kind the patch returned"
    );
    let error = outcome.error().expect("the error is still visible");
    assert!(
        matches!(error, LinkError::Store(_)),
        "the failure carries the LinkError: {error}"
    );
    let row = outcome.to_string();
    assert!(
        row.contains("failed (store)"),
        "the row names the kind: {row}"
    );
    assert!(
        row.contains(&error.to_string()),
        "the row carries the failure's reason: {row}"
    );
    assert!(
        bad_moved.is_empty(),
        "a refused reload leaves no spurious relocation behind"
    );

    // W78 atomicity: the previous version, its binding, GOT entry, and
    // executed answer are unchanged.
    assert_eq!(
        image.binding(SYMBOL).expect("bound"),
        before,
        "the image keeps the previous version's binding"
    );
    assert_eq!(
        image.entry(SYMBOL).expect("the entry reads"),
        before_entry,
        "the GOT entry still publishes the previous slot"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 2,
        "the image still executes the previous version after the failure"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A reload whose index names a missing record reports the integrity kind
/// and leaves the image on its previous version.
#[test]
fn a_missing_record_reports_integrity_and_leaves_the_image_unchanged() {
    let isa = host_isa();
    let dir = scratch("missing");
    let mut store = FileStore::create(&dir.join("ingots.cas")).expect("the store creates");
    let (mut image, handle, linked, _) = cold_session(isa, &mut store);
    let state = 0x3000_u64;
    let before = image.binding(SYMBOL).expect("bound");

    let phantom = Key::domain("smelt image w89 phantom", &[&SYMBOL.to_le_bytes()]);
    let index = CrateIngotIndex::new(vec![phantom]);
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            crate_ingot_index_key(CRATE),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");

    let mut moved: Vec<u64> = Vec::new();
    let outcome = reload_crate_ingots_outcome(&store, &mut image, CRATE, &linked, &mut moved);
    assert_eq!(outcome.failure_kind(), Some(ReloadFailureKind::Integrity));
    assert!(matches!(outcome.error(), Some(LinkError::Integrity(_))));
    assert!(
        outcome.to_string().contains("failed (integrity)"),
        "the outcome row names the integrity kind: {outcome}"
    );
    assert_eq!(
        image.binding(SYMBOL).expect("bound"),
        before,
        "the image keeps its previous binding"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 1,
        "the previous version still executes"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A good reload after a failed one still lands: the loop survives the
/// failure and the next save patches the image.
#[test]
fn a_good_reload_after_a_failed_one_still_lands() {
    let isa = host_isa();
    let dir = scratch("recover");
    let mut store = FileStore::create(&dir.join("ingots.cas")).expect("the store creates");
    let (mut image, handle, linked, _) = cold_session(isa, &mut store);
    let state = 0x4000_u64;

    let (key_bad, ingot_bad) = bad_ingot(isa, 2);
    publish(&mut store, &[(key_bad, ingot_bad)], &[key_bad]);
    let mut moved: Vec<u64> = Vec::new();
    let failed = reload_crate_ingots_outcome(&store, &mut image, CRATE, &linked, &mut moved);
    assert_eq!(failed.failure_kind(), Some(ReloadFailureKind::Store));
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 1,
        "the failed reload left the first version executing"
    );

    let (key_v4, ingot_v4) = version_ingot(isa, 4);
    publish(&mut store, &[(key_v4, ingot_v4)], &[key_v4]);
    let good = reload_crate_ingots_outcome(&store, &mut image, CRATE, &linked, &mut moved);
    assert!(good.is_patched(), "the next good reload lands");
    let reload = good.into_result().expect("the good reload lands");
    assert_eq!(reload.patched.len(), 1);
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 4,
        "the image serves the version the loop reloaded after the failure"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
