//! The `smelt run` reload bench: the hot-reload loop's image-side steps at
//! scale.
//!
//! Run with `cargo bench` or `cargo test --benches`. It writes a crate's
//! synthetic-but-real-format ingot set into a real `FileStore`, links it
//! through the W16 store→image edge, then rewrites the derivation with a
//! changed body for every symbol and drives the W20 reload edge —
//! re-probing the replaced index, hot-patching every bound symbol through
//! its §2.5.4 GOT release store, and re-publishing the callers whose
//! direct-call sites name moved slots. It prints per-operation cost
//! against the plan's derivations (§4.1: "~120 ns/fn zero-copy" link;
//! §2.5.4: patch "≈ ~1 µs, no execution stall") — both through the
//! store's verify-per-read edge and in-hand on the image — and asserts
//! every GOT entry still resolves to a live slot holding the new
//! version's bytes, so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    FileStore, ImagePlan, Ingot, IngotBuilder, Key, Reloc, RelocKind, Store, Tag,
    crate_ingot_index_key,
};
use smelt_image::{LinkedKeys, link_crate_ingots, reload_crate_ingots};

/// The fixture set: 250 leaves plus their 250 callers — the loop's real
/// shape is a crate of bodies calling bodies, so the reload's caller
/// re-publication is measured beside the patch itself. The store-path
/// numbers re-verify the committed segment per probe (INV-01's
/// verify-per-read honesty), so the scale stays where that cost is
/// linear-in-records rather than quadratic-dominant.
const PAIRS: u64 = 250;

/// A leaf ingot: `mov eax, imm32; ret` shaped bytes returning its symbol
/// id, so a slot's first code word names the version that occupies it.
fn leaf(symbol: u64, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt run bench leaf",
        &[&version.to_le_bytes(), &symbol.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let imm = symbol.wrapping_mul(version).wrapping_add(1);
    let mut code = vec![0xB8];
    code.extend_from_slice(&u32::try_from(imm).unwrap_or(u32::MAX).to_le_bytes());
    code.push(0xC3);
    builder.code(&code);
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// A caller ingot: the leaf's shape plus one direct-call relocation to
/// `callee` — the §2.5.3 x86-64 `CALL rel32` site the reload re-publishes
/// when the callee's slot moves. The body reserves the relocation's span
/// inside its own bytes (the W12 emit's nop-span discipline): the patch
/// writes five bytes at code offset 6, inside a twelve-byte body.
fn caller(symbol: u64, version: u64, callee: u64) -> Ingot {
    let key = Key::domain(
        "smelt run bench caller",
        &[&version.to_le_bytes(), &symbol.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let imm = symbol.wrapping_mul(version).wrapping_add(1);
    let mut code = vec![0xB8];
    code.extend_from_slice(&u32::try_from(imm).unwrap_or(u32::MAX).to_le_bytes());
    code.extend_from_slice(&[0x90, 0xE8, 0x00, 0x00, 0x00, 0x00, 0xC3]);
    builder.code(&code);
    builder.reloc(Reloc::new(6, RelocKind::RipRel, callee));
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// Every bound slot serves the version its derivation wrote: a leaf's
/// imm32 names its v2 (symbol * 2 + 1), a re-published caller's names its
/// unchanged v1 (symbol + 1) — the GOT entries resolve to live slots
/// holding the right bytes.
fn verify_versions(image: &smelt_cas::Image) {
    for symbol in 1..=PAIRS {
        let leaf_expected = symbol.wrapping_mul(2).wrapping_add(1);
        let binding = image.binding(symbol).expect("the leaf stays bound");
        let bytes = image
            .code_at(binding.slot_addr, binding.code_len)
            .expect("the leaf slot reads");
        let imm = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        assert_eq!(u64::from(imm), leaf_expected, "the patched leaf {symbol}");

        let caller_symbol = PAIRS + symbol;
        let caller_expected = caller_symbol.wrapping_add(1);
        let binding = image
            .binding(caller_symbol)
            .expect("the caller stays bound");
        let bytes = image
            .code_at(binding.slot_addr, binding.code_len)
            .expect("the caller slot reads");
        let imm = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        assert_eq!(
            u64::from(imm),
            caller_expected,
            "the republished caller {caller_symbol}"
        );
    }
}

/// Write `ingots` as the crate's derivation: one `Tag::Ingot` record per
/// compile key plus the crate's `Tag::IngotIndex` — the emit's publication
/// point, replaced wholesale by the next derivation.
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
            crate_ingot_index_key("benched"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
}

fn main() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-run-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the bench scratch dir creates");
    let mut store = FileStore::create(&dir.join("ingots.cas")).expect("the bench store creates");

    // The v1 derivation: leaves first, then their callers (the link's
    // callees-first order is the index's, the caller links resolve).
    let leaves: Vec<Ingot> = (1..=PAIRS).map(|symbol| leaf(symbol, 1)).collect();
    let callers: Vec<Ingot> = (1..=PAIRS)
        .map(|symbol| caller(PAIRS + symbol, 1, symbol))
        .collect();
    let v1: Vec<Ingot> = leaves.iter().chain(callers.iter()).cloned().collect();
    write_derivation(&mut store, &v1);

    // The cold path the run lifecycle drives: the W16 store→image link.
    let mut image = smelt_cas::Image::in_memory(ImagePlan::dev()).expect("the image opens");
    let started = Instant::now();
    let first = link_crate_ingots(&store, &mut image, "benched").expect("the v1 set links");
    let cold_link = started.elapsed();
    assert_eq!(first.bindings.len(), v1.len(), "every v1 record bound");

    // The v2 derivation: every leaf's body changed (new compile key, same
    // stable symbol) — the edit-a-body case at crate scale — while the
    // callers' bodies are re-served under their unchanged keys, exactly
    // the CORPUS-2 shape (libb's doubled never moves; its callee does).
    let leaves2: Vec<Ingot> = (1..=PAIRS).map(|symbol| leaf(symbol, 2)).collect();
    let v2: Vec<Ingot> = leaves2.into_iter().chain(callers.iter().cloned()).collect();
    write_derivation(&mut store, &v2);

    let known: LinkedKeys = first
        .bindings
        .iter()
        .map(|bound| (bound.key, bound.binding.symbol))
        .collect();

    // The reload edge: re-probe the replaced index, hot-patch every bound
    // symbol through its GOT entry, re-publish the callers against the
    // moved slots.
    let started = Instant::now();
    let mut moved: Vec<u64> = Vec::new();
    let reload = reload_crate_ingots(&store, &mut image, "benched", &known, &mut moved)
        .expect("the v2 set reloads");
    let reload_time = started.elapsed();

    // The plan's shape: every changed body patched, every caller of a
    // moved callee re-published against the new slots, and every GOT
    // entry resolving to a slot that holds the right version's bytes
    // (each body's imm32 names the version that occupies it).
    assert_eq!(
        reload.patched.len(),
        usize::try_from(PAIRS).unwrap_or(usize::MAX),
        "every changed leaf patched"
    );
    assert_eq!(
        reload.republished.len(),
        usize::try_from(PAIRS).unwrap_or(usize::MAX),
        "every caller of a moved callee re-published"
    );
    assert!(
        reload.linked.is_empty(),
        "no new symbols in this derivation"
    );
    verify_versions(&image);

    // The plan's in-hand bases, beside the store-path numbers: a fresh
    // image links and patches the same records without the store edge, so
    // the §4.1 (~120 ns/fn link) and §2.5.4 (~1 µs patch) derivations are
    // measured against the image work they derive, not the store's
    // verify-per-read honesty.
    let mut in_hand =
        smelt_cas::Image::in_memory(ImagePlan::dev()).expect("the in-hand image opens");
    let started = Instant::now();
    for ingot in &v1 {
        in_hand.link(ingot).expect("the in-hand v1 links");
    }
    let in_hand_link = started.elapsed();
    let started = Instant::now();
    for ingot in &v2 {
        let symbol = ingot.header().symbol;
        if in_hand.binding(symbol).is_ok() {
            in_hand
                .hot_patch(symbol, ingot)
                .expect("the in-hand v2 patches");
        } else {
            in_hand.link(ingot).expect("the in-hand v2 links");
        }
    }
    let in_hand_patch = started.elapsed();

    let total = usize::try_from(PAIRS * 2).unwrap_or(usize::MAX);
    let per_reload_ns = reload_time.as_nanos() / u128::try_from(total).unwrap_or(1);
    let per_cold_ns = cold_link.as_nanos() / u128::try_from(total).unwrap_or(1);
    let per_link_ns = in_hand_link.as_nanos() / u128::try_from(total).unwrap_or(1);
    let per_patch_ns = in_hand_patch.as_nanos() / u128::try_from(total).unwrap_or(1);
    println!(
        "w20 reload record: {} bodies re-derived — the FileStore→reload path \
         (probe + vouch + hot-patch + caller re-publish) {} ms total, \
         {} ns/body; the W16 cold link through the same store edge \
         {} ns/body; the §4.1 in-hand link basis {} ns/body (derivation \
         ~120 ns/fn); the §2.5.4 in-hand patch basis {} ns/body (derivation \
         ~1 µs) — runner: this host (development class, REF-class p99 \
         pending the G3 REF lane), corpus: synthetic 2×{} set, command: \
         cargo bench -p smelt --bench run",
        total,
        reload_time.as_millis(),
        per_reload_ns,
        per_cold_ns,
        per_link_ns,
        per_patch_ns,
        PAIRS,
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = black_box(&reload);
}
