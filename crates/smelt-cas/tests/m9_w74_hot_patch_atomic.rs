//! W74 acceptance: hot-patch atomicity in the image.
//!
//! A hot patch publishes a new version in a fresh slot and flips the symbol's
//! GOT entry once. When any step of that publish fails — an unencodable
//! relocation, a missing target, an ingot the image cannot place — the image
//! must keep the previous version: the error is returned, the previous
//! binding, its GOT entry, its code, and the symbol's compile identity and
//! relocation table stay unchanged, and the previous body still executes.
//!
//! The bodies are real machine code for the host ISA, executed through the
//! same GOT entry handle a long-lived caller holds across patches.

#![cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]

use smelt_cas::{
    EntryHandle, Error, Image, ImagePlan, Ingot, IngotBuilder, Isa, Key, Reloc, RelocKind,
};

/// The one long-lived symbol every version replaces.
const SYMBOL: u64 = 0x7401;
/// The second operand every version adds.
const SALT: u64 = 0x0A11;
/// A symbol no image ever binds, for the missing-target failure.
const ABSENT: u64 = 0xDEAD_BEEF;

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
fn version_ingot(isa: Isa, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt cas w74 hot patch atomic",
        &[&SYMBOL.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&version_body(isa, version));
    builder.finish().expect("the version ingot builds")
}

/// A version ingot whose publish cannot complete: the code is valid, but a
/// relocation names a symbol no image binds.
fn missing_target_ingot(isa: Isa, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt cas w74 hot patch atomic missing target",
        &[&SYMBOL.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&version_body(isa, version));
    builder.reloc(Reloc::new(0, RelocKind::GotIndirectCall, ABSENT));
    builder.finish().expect("the failing ingot builds")
}

/// A version ingot whose publish cannot complete: a relocation kind the
/// image has no encoder for.
fn unencodable_ingot(isa: Isa, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt cas w74 hot patch atomic unencodable",
        &[&SYMBOL.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&version_body(isa, version));
    builder.reloc(Reloc::new(0, RelocKind::LdrLit, 0));
    builder.finish().expect("the failing ingot builds")
}

/// A dev image with ample slots, rodata, and GOT entries.
fn dev_plan() -> ImagePlan {
    ImagePlan {
        slots: 8 * 4096,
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

/// A fresh image with version 0 linked and its entry handle.
fn linked_image(isa: Isa, plan: ImagePlan) -> (Image, EntryHandle) {
    let mut image = Image::dual_mapped(plan)
        .expect("the dual-mapped image opens")
        .with_isa(isa);
    image
        .link(&version_ingot(isa, 0))
        .expect("the first version links");
    let handle = image
        .entry_handle(SYMBOL)
        .expect("the entry publishes version 0");
    (image, handle)
}

#[test]
fn a_successful_patch_executes_the_new_behaviour() {
    let isa = host_isa();
    let (mut image, handle) = linked_image(isa, dev_plan());
    let state = 0x1000_u64;
    assert_eq!(call(&handle, state, SALT, isa), state + SALT);

    let patched = image
        .hot_patch(SYMBOL, &version_ingot(isa, 1))
        .expect("the patch applies");
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 1,
        "the new behaviour executes through the same GOT entry"
    );
    assert_eq!(
        image.entry(SYMBOL).expect("the entry reads"),
        patched.slot_addr
    );
}

#[test]
fn a_failed_patch_returns_the_error_and_the_previous_version_executes() {
    let isa = host_isa();
    let (mut image, handle) = linked_image(isa, dev_plan());
    let state = 0x2222_u64;
    let before = image.binding(SYMBOL).expect("bound");
    let before_entry = image.entry(SYMBOL).expect("the entry reads");
    let before_code = image
        .code_at(before.slot_addr, before.code_len)
        .expect("the old slot reads")
        .to_vec();
    assert_eq!(call(&handle, state, SALT, isa), state + SALT);

    // Plant a failure during publish: the code is valid but a relocation
    // names a symbol the image has not bound.
    let err = image
        .hot_patch(SYMBOL, &missing_target_ingot(isa, 2))
        .unwrap_err();
    assert_eq!(err, Error::NotFound, "the publish failure is reported");

    assert_eq!(
        image.binding(SYMBOL).expect("bound"),
        before,
        "the map entry keeps the previous binding"
    );
    assert_eq!(
        image.entry(SYMBOL).expect("the entry reads"),
        before_entry,
        "the GOT entry still publishes the previous slot"
    );
    assert_eq!(
        image
            .code_at(before.slot_addr, before.code_len)
            .expect("the old slot reads"),
        before_code,
        "the previous slot's bytes are untouched"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT,
        "the previous version still executes after the failed patch"
    );
}

#[test]
fn a_patch_the_image_cannot_place_leaves_the_previous_version_executable() {
    let isa = host_isa();
    // One 64-byte granule holds v0; v1's fresh placement overflows and the
    // relayout has nothing to reclaim, so the patch reports Full.
    let plan = ImagePlan {
        slots: 64,
        rodata: 4096,
        got_entries: 8,
        data: 64,
        unwind: 4096,
    };
    let (mut image, handle) = linked_image(isa, plan);
    let state = 0x3333_u64;
    let before = image.binding(SYMBOL).expect("bound");

    let err = image.hot_patch(SYMBOL, &version_ingot(isa, 1)).unwrap_err();
    assert_eq!(err, Error::Full, "the exhausted placement is reported");
    assert_eq!(
        image.binding(SYMBOL).expect("bound"),
        before,
        "the binding is unchanged"
    );
    assert_eq!(
        image.entry(SYMBOL).expect("the entry reads"),
        before.slot_addr,
        "the GOT entry still publishes the previous slot"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT,
        "the previous version still executes"
    );
}

#[test]
fn a_second_failed_patch_leaves_the_image_unchanged_with_no_torn_binding() {
    let isa = host_isa();
    let (mut image, handle) = linked_image(isa, dev_plan());
    let state = 0x4444_u64;
    let before = image.binding(SYMBOL).expect("bound");
    let before_entry = image.entry(SYMBOL).expect("the entry reads");
    let before_journal = image.publish_journal().len();
    let before_code = image
        .code_at(before.slot_addr, before.code_len)
        .expect("the old slot reads")
        .to_vec();

    assert_eq!(
        image
            .hot_patch(SYMBOL, &missing_target_ingot(isa, 2))
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        image
            .hot_patch(SYMBOL, &unencodable_ingot(isa, 3))
            .unwrap_err(),
        Error::Layout
    );

    // No torn binding: the map entry, GOT entry, code bytes, and publish
    // journal are exactly as before the two failed patches.
    assert_eq!(image.binding(SYMBOL).expect("bound"), before);
    assert_eq!(image.entry(SYMBOL).expect("the entry reads"), before_entry);
    assert_eq!(
        image
            .code_at(before.slot_addr, before.code_len)
            .expect("the old slot reads"),
        before_code
    );
    assert_eq!(
        image.publish_journal().len(),
        before_journal,
        "a failed publish records no publish"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT,
        "the previous version still executes after both failures"
    );

    // The compile identity stayed on the live version: re-linking the failed
    // patch's ingot is the honest conflict, while the live version re-links
    // idempotently.
    let failed = missing_target_ingot(isa, 2);
    assert_eq!(
        image.link(&failed).unwrap_err(),
        Error::Conflict,
        "the failed patch's key did not replace the live identity"
    );

    // A later successful patch still works: the failed patches left no
    // inconsistent relocation table or binding behind.
    let patched = image
        .hot_patch(SYMBOL, &version_ingot(isa, 4))
        .expect("the next patch applies");
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 4,
        "the image recovers and publishes the next version"
    );
    assert_eq!(
        image.entry(SYMBOL).expect("the entry reads"),
        patched.slot_addr
    );
}
