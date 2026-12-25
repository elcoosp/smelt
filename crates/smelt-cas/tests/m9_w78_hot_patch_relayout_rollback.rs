//! W78 acceptance: a failed hot patch that triggered a §2.5.5 relayout must
//! leave the image in its pre-patch observable state.
//!
//! W74 restored the patched symbol's binding after a failed publish, but when
//! the patch also triggered a relayout the compacted layout stayed in place:
//! the live versions sat at their relocated addresses and the writer cursors
//! named the compaction. W78 rolls the relayout back — every moved function
//! returns to its original slot and is re-published there — so the previous
//! version executes from its original address, the bindings, cursors,
//! identity keys, and publish journal match the pre-patch image, and a later
//! successful patch still lands.

#![cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]

use smelt_cas::{
    EntryHandle, Error, Image, ImagePlan, Ingot, IngotBuilder, Isa, Key, Reloc, RelocKind,
};

/// The symbol the failing patch targets.
const SYMBOL: u64 = 0x7801;
/// A second live symbol, so the relayout has a live set to compact.
const OTHER: u64 = 0x7802;
/// A fresh symbol linked after a failed patch to observe the restored cursors.
const FRESH: u64 = 0x7803;
/// The second operand every version adds.
const SALT: u64 = 0x0A11;
/// A symbol no image ever binds, for the missing-target failure.
const ABSENT: u64 = 0xDEAD_BEEF;
/// The failing version's code length: at the post-relayout slot it overflows
/// the slots region in `rollback_plan`, forcing the relayout before `emit`.
const FAILING_CODE_LEN: usize = 128;
/// The failing version's rodata and unwind payloads, so the failed placement
/// advances those cursors too and the rollback must reclaim them.
const FAILING_PAYLOAD_LEN: usize = 32;

/// The host ISA the fixture bodies encode for.
fn host_isa() -> Isa {
    #[cfg(target_arch = "aarch64")]
    {
        Isa::Aarch64
    }
    #[cfg(target_arch = "x86_64")]
    {
        Isa::X86_64
    }
}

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

/// A version ingot whose body is `a + b + version`.
fn version_ingot(isa: Isa, symbol: u64, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt cas w78 hot patch relayout rollback",
        &[&symbol.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&version_body(isa, version));
    builder.finish().expect("the version ingot builds")
}

/// A version ingot that cannot publish and is long enough to force the
/// relayout before its missing-target relocation fails: the code is valid,
/// but a relocation names a symbol no image binds.
fn failing_after_relayout_ingot(isa: Isa, symbol: u64, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt cas w78 hot patch relayout rollback failing",
        &[&symbol.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let mut code = version_body(isa, version);
    code.resize(FAILING_CODE_LEN, 0);
    builder.code(&code);
    builder.rodata(&[0x5A; FAILING_PAYLOAD_LEN]);
    builder.unwind(&[0x11; FAILING_PAYLOAD_LEN]);
    builder.reloc(Reloc::new(0, RelocKind::GotIndirectCall, ABSENT));
    builder.finish().expect("the failing ingot builds")
}

/// The plan the rollback scenario runs in: four 64-byte granules hold the
/// two initial versions and the successful hot patch. The failed patch's
/// 128-byte code overflows at the pre-patch cursor (192) and only fits at
/// the post-relayout cursor (128), so the relayout runs before `emit` fails.
fn rollback_plan() -> ImagePlan {
    ImagePlan {
        slots: 256,
        rodata: 2 * 4096,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    }
}

/// Execute the published version with the two arriving words.
fn call(handle: &EntryHandle, a: u64, b: u64, isa: Isa) -> u64 {
    match isa {
        Isa::Aarch64 => handle.call_aarch64_words(a, b),
        Isa::X86_64 => handle.call_x86_64_words(a, b),
    }
}

/// An image with both symbols bound and `SYMBOL` hot-patched once, so the
/// next patch's placement overflows and triggers a relayout that moves both
/// live bindings down into the reclaimed slots.
fn prepared_image(isa: Isa) -> (Image, EntryHandle, EntryHandle) {
    let mut image = Image::dual_mapped(rollback_plan())
        .expect("the dual-mapped image opens")
        .with_isa(isa);
    image
        .link(&version_ingot(isa, SYMBOL, 0))
        .expect("the first symbol links");
    image
        .link(&version_ingot(isa, OTHER, 0))
        .expect("the second symbol links");
    image
        .hot_patch(SYMBOL, &version_ingot(isa, SYMBOL, 1))
        .expect("the first patch applies");
    let handle = image
        .entry_handle(SYMBOL)
        .expect("the patched symbol publishes");
    let other_handle = image
        .entry_handle(OTHER)
        .expect("the second symbol publishes");
    (image, handle, other_handle)
}

#[test]
fn a_failed_patch_after_relayout_leaves_the_old_version_at_its_original_address() {
    let isa = host_isa();
    let (mut image, handle, other_handle) = prepared_image(isa);
    let state = 0x5100_u64;
    let before = image.binding(SYMBOL).expect("bound");
    let before_entry = image.entry(SYMBOL).expect("the entry reads");
    let before_code = image
        .code_at(before.slot_addr, before.code_len)
        .expect("the old slot reads")
        .to_vec();
    let before_other = image.binding(OTHER).expect("bound");
    assert_eq!(
        before.slot_addr, 128,
        "the first hot patch landed in the third granule"
    );
    assert_eq!(
        before_other.slot_addr, 64,
        "the second symbol landed in the second granule"
    );
    assert_eq!(call(&handle, state, SALT, isa), state + SALT + 1);
    assert_eq!(call(&other_handle, state, SALT, isa), state + SALT);

    let err = image
        .hot_patch(SYMBOL, &failing_after_relayout_ingot(isa, SYMBOL, 2))
        .unwrap_err();
    assert_eq!(err, Error::NotFound, "the publish failure is reported");

    assert_eq!(
        image.binding(SYMBOL).expect("bound"),
        before,
        "the patched symbol keeps its pre-relayout slot"
    );
    assert_eq!(
        image.entry(SYMBOL).expect("the entry reads"),
        before_entry,
        "the GOT entry still publishes the original slot"
    );
    assert_eq!(
        image.binding(OTHER).expect("bound"),
        before_other,
        "the live neighbour returns to its pre-relayout slot"
    );
    assert_eq!(
        image.entry(OTHER).expect("the entry reads"),
        before_other.slot_addr,
        "the live neighbour's GOT entry is re-published at its original slot"
    );
    assert_eq!(
        image
            .code_at(before.slot_addr, before.code_len)
            .expect("the old slot reads"),
        before_code,
        "the old version's bytes are restored at the original address"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 1,
        "the previous version executes from its original address"
    );
    assert_eq!(
        call(&other_handle, state, SALT, isa),
        state + SALT,
        "the relocated neighbour also executes after the rollback"
    );
}

#[test]
fn a_failed_patch_after_relayout_restores_bindings_cursors_and_identity_keys() {
    let isa = host_isa();
    let (mut image, handle, _) = prepared_image(isa);
    let layout = image.layout();
    let state = 0x6100_u64;
    let before = image.binding(SYMBOL).expect("bound");
    let before_other = image.binding(OTHER).expect("bound");
    let before_entry = image.entry(SYMBOL).expect("the entry reads");
    let before_journal = image.publish_journal().len();

    let failed = failing_after_relayout_ingot(isa, SYMBOL, 2);
    assert_eq!(
        image.hot_patch(SYMBOL, &failed).unwrap_err(),
        Error::NotFound
    );

    // Bindings, GOT entries, and publish journal equal the pre-patch state.
    assert_eq!(image.binding(SYMBOL).expect("bound"), before);
    assert_eq!(image.binding(OTHER).expect("bound"), before_other);
    assert_eq!(image.entry(SYMBOL).expect("the entry reads"), before_entry);
    assert_eq!(
        image.publish_journal().len(),
        before_journal,
        "the failed patch and its rolled-back relayout record no publish"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 1,
        "the previous version still executes"
    );

    // The compile identity stayed on the live version: the failed ingot's
    // key is a conflict, while the live version re-links idempotently.
    assert_eq!(
        image.link(&failed).unwrap_err(),
        Error::Conflict,
        "the failed patch's key did not replace the live identity"
    );
    assert_eq!(
        image
            .link(&version_ingot(isa, SYMBOL, 1))
            .expect("the live version re-links idempotently"),
        before,
        "the live identity still resolves to the original binding"
    );

    // The writer cursors are restored to the pre-patch ones: a fresh link
    // lands at the original slot cursor (the fourth granule) and at the
    // original rodata/unwind bases, not after the failed placement's moves.
    let fresh = version_ingot(isa, FRESH, 0);
    let binding = image.link(&fresh).expect("the fresh symbol links");
    assert_eq!(
        binding.slot_addr, 192,
        "the slot cursor was restored to the pre-patch placement"
    );
    assert_eq!(
        image
            .rodata_addr_of(&binding, 0)
            .expect("the rodata address reads"),
        layout.rodata_base,
        "the rodata cursor was restored to the pre-patch bump"
    );
    assert_eq!(
        image
            .unwind_addr_of(&binding)
            .expect("the unwind address reads"),
        layout.unwind_base,
        "the unwind cursor was restored to the pre-patch bump"
    );
}

#[test]
fn a_successful_patch_after_a_failed_relayout_patch_still_lands() {
    let isa = host_isa();
    let (mut image, handle, other_handle) = prepared_image(isa);
    let state = 0x7100_u64;

    assert_eq!(
        image
            .hot_patch(SYMBOL, &failing_after_relayout_ingot(isa, SYMBOL, 2))
            .unwrap_err(),
        Error::NotFound
    );

    let patched = image
        .hot_patch(SYMBOL, &version_ingot(isa, SYMBOL, 4))
        .expect("the next patch applies");
    assert_eq!(
        patched.slot_addr, 192,
        "the next patch lands at the restored cursor"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 4,
        "the image recovers and publishes the next version"
    );
    assert_eq!(
        image.entry(SYMBOL).expect("the entry reads"),
        patched.slot_addr
    );
    assert_eq!(
        call(&other_handle, state, SALT, isa),
        state + SALT,
        "the live neighbour still executes after the recovery patch"
    );
}
