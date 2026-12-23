//! W19 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3):
//!
//! > "**W19 · x86-64 RIP-relative patching + lane · M · deps: W16.**
//! >  Deliverables: CALL rel32 / MOV RIP-relative encodings; Linux x86-64
//! >  lane runs the link+execute fixture.
//! >  Acceptance: `m3_x86_64.rs` green in CI."
//!
//! The evidence attaches to the W16 crate's real path: the same §2.5.6
//! record stream links through `link_crate_ingots` into the §2.5.1 dev
//! reservation with the image's §2.5.3 dialect set to x86-64, the patched
//! bytes are verified against the plan's own encodings ("x86-64
//! RIP-relative: `CALL rel32` = `0xE8 || le32(target-(pc+5))`; `MOV
//! r64,[RIP+disp32]` = `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-
//! (pc+7))`"), and the linked fixtures execute through the §2.5.4 GOT
//! release store on the Linux x86-64 lane. The kinds §2.5.3 gives no
//! x86-64 encoder for are refused with the same honest
//! [`smelt_cas::Error::Layout`] the `LdrLit` rejection established —
//! inventing one here would be a second format.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the dev
// dependency.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::path::{Path, PathBuf};

use smelt_cas::{Error, Image, ImagePlan, Ingot, IngotBuilder, Isa, Key, Reloc, RelocKind};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_cas::{FileStore, Store, Tag};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_image::{dev_image_for, link_crate_ingots};

/// The x86-64 execution lane the plan's Linux fixtures run on (§6): the
/// fixtures execute only where their machine code executes.
macro_rules! on_x86_64_linux {
    ($($body:tt)*) => {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            $($body)*
        }
    };
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w19-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The RAM core's small plan (the dev plan's total allocates eagerly, so
/// byte-level assertions run on this): the §2.5.1 region ordering kept.
fn small_plan() -> ImagePlan {
    ImagePlan {
        slots: 3 * 4096,
        rodata: 2 * 4096,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    }
}

/// A leaf body: `mov eax, imm32; ret` answering `answer`, so an executed
/// binding identifies the fixture it was linked from.
fn leaf_ingot(symbol: u64, answer: u32) -> Ingot {
    let key = Key::domain("smelt image w19 leaf", &[&symbol.to_le_bytes()]);
    let mut code = Vec::with_capacity(6);
    code.push(0xB8); // mov eax, imm32
    code.extend_from_slice(&answer.to_le_bytes());
    code.push(0xC3); // ret
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.rodata(&answer.to_le_bytes());
    builder.finish().expect("the leaf ingot builds")
}

/// A caller body with the §2.5.3 x86-64 direct-call form reserved:
/// `mov eax, 21` (5 B), the 5-byte nop span the `Bl` relocation patches
/// (`0F 1F 44 00 00`, code offset 5), `ret`. Patched, it answers the
/// callee's value through the call; unpatched, the nop span survives and
/// the body answers 21 — the planted control's deterministic mismatch.
fn caller_ingot(symbol: u64, callee: u64) -> Ingot {
    let key = Key::domain("smelt image w19 caller", &[&symbol.to_le_bytes()]);
    let mut code = Vec::with_capacity(11);
    code.push(0xB8); // mov eax, imm32 (the unpatched fallback answer)
    code.extend_from_slice(&21_u32.to_le_bytes());
    code.extend_from_slice(&[0x0F, 0x1F, 0x44, 0x00, 0x00]); // nop span
    code.push(0xC3); // ret
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.reloc(Reloc::new(5, RelocKind::Bl, callee));
    builder.finish().expect("the caller ingot builds")
}

/// A rodata body with the §2.5.3 x86-64 RIP-relative load reserved: the
/// 7-byte span the `RodataPtr` relocation patches (code offset 0) sits in
/// front of `ret`. Patched, the span is `mov rax, [rip+disp32]` — the
/// §2.5.3 form, a load through the RIP-relative target — so the executed
/// body answers the rodata qword the image appended (the fixture's u32 in
/// its low half). The span's pre-patch content is the 7-byte canonical
/// nop, so the planted skip executes the unpatched fallback instead.
fn rodata_ingot(symbol: u64) -> Ingot {
    let key = Key::domain("smelt image w19 rodata", &[&symbol.to_le_bytes()]);
    let mut code = Vec::with_capacity(8);
    code.extend_from_slice(&[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00]); // 7-byte nop span
    code.push(0xC3); // ret
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.rodata(&7_u32.to_le_bytes());
    builder.reloc(Reloc::new(0, RelocKind::RodataPtr, 0));
    builder.finish().expect("the rodata ingot builds")
}

/// Write `ingots` into a real `FileStore` the way the W12 emit does: one
/// `Tag::Ingot` record per compile key plus the crate's `Tag::IngotIndex`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn write_crate_store(dir: &Path, name: &str, ingots: &[Ingot]) -> FileStore {
    let mut store = FileStore::create(&dir.join("ingots.cas")).expect("the store creates");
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
            smelt_cas::crate_ingot_index_key(name),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
    store
}

/// The §5 W19 x86-64 dialect: the §2.5.3 base words are asserted on the
/// bytes the real patch wrote — `CALL rel32` for the direct-call form,
/// composed from the plan's own arithmetic, plus the deterministic
/// execution through the GOT on the Linux x86-64 lane. The record stream
/// arrives through the crate seam ([`link_crate_ingots`]), not in-hand
/// records, so the whole §2.5.6 store→cast→patch→publish path runs under
/// the dialect.
// The §2.5.2 dual map is the Linux memfd two-mmap, and macOS with §5 W18's
// `mach_vm_remap` alias: the fixture executes only where its machine code executes,
// so the test is the §6 linux-x86-64 lane's (the repo's platform-gate
// convention, as in `m2_forge_real.rs`).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_x86_64_dialect_patches_and_executes_the_call_rel32_base_words() {
    let dir = scratch("call-rel32");
    let leaf = leaf_ingot(1, 42);
    let caller = caller_ingot(2, 1);
    let store = write_crate_store(&dir, "dialect", &[leaf, caller]);

    let mut image = dev_image_for(Isa::X86_64).expect("the §2.5.1 dev reservation opens");
    assert_eq!(
        image.isa(),
        Isa::X86_64,
        "the seam's dialect is the one the link patches for"
    );
    let link = link_crate_ingots(&store, &mut image, "dialect").expect("the crate links");
    assert_eq!(link.bindings.len(), 2, "both records bound");
    let (bound_leaf, call) = (&link.bindings[0], &link.bindings[1]);
    assert!(
        call.cross_function,
        "the caller carries the §2.5.6 code-control relocation"
    );

    // The patched bytes are the plan's §2.5.3 x86-64 words, composed from
    // the plan's own formula: "CALL rel32 = 0xE8 || le32(target-(pc+5))".
    let pc = call.binding.slot_addr + 5; // the relocation's code offset
    let target = bound_leaf.binding.slot_addr;
    let disp = u32::try_from(target.wrapping_sub(pc + 5) & 0xFFFF_FFFF)
        .expect("the masked displacement fits u32");
    let mut expected = Vec::with_capacity(5);
    expected.push(0xE8);
    expected.extend_from_slice(&disp.to_le_bytes());
    let span = image
        .code_at(call.binding.slot_addr, call.binding.code_len)
        .expect("the linked slot reads");
    assert_eq!(
        &span[5..10],
        expected.as_slice(),
        "the Bl relocation patches the §2.5.3 CALL rel32 at its site"
    );
    assert_eq!(span[5], 0xE8, "the CALL opcode is the plan's 0xE8");

    // The linked caller executes the callee through the §2.5.4 publish:
    // the entry resolves via the GOT and the body answers the callee's 42.
    on_x86_64_linux! {
        let executed = image
            .entry_handle(call.binding.symbol)
            .expect("the caller published")
            .call_x86_64();
        assert_eq!(
            executed, 42,
            "the patched CALL rel32 reaches the callee's body"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The §5 W19 MOV RIP-relative encoding: the `RodataPtr` relocation
/// patches as `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))`
/// — the §2.5.3 form — and the body dereferences the image-appended
/// rodata through it.
#[test]
fn the_x86_64_dialect_patches_rodata_as_the_rip_relative_mov() {
    let rodata_fn = rodata_ingot(3);
    let mut image = Image::in_memory(small_plan())
        .expect("the plan fits")
        .with_isa(Isa::X86_64);
    let binding = image.link(&rodata_fn).expect("the rodata body links");

    let rod_addr = image
        .rodata_addr_of(&binding, 0)
        .expect("the rodata address resolves");
    let pc = binding.slot_addr; // the relocation's code offset is 0
    let disp = u32::try_from(rod_addr.wrapping_sub(pc + 7) & 0xFFFF_FFFF)
        .expect("the masked displacement fits u32");
    let mut expected = Vec::with_capacity(7);
    expected.extend_from_slice(&[0x48, 0x8B, 0x05]); // REX.W + 0x8B + ModRM(00,reg=0,101)
    expected.extend_from_slice(&disp.to_le_bytes());
    let span = image
        .code_at(binding.slot_addr, binding.code_len)
        .expect("the linked slot reads");
    assert_eq!(
        &span[0..7],
        expected.as_slice(),
        "the RodataPtr relocation patches the §2.5.3 MOV r64,[RIP+disp32]"
    );
    assert_eq!(
        span[2] & 0b0011_1000,
        0,
        "the ModRM reg field is register 0 (RAX), the §2.5.3 encoding's reg index"
    );

    // The dereference answers the record's rodata u32 on the execution lane.
    on_x86_64_linux! {
        let mut runtime = dev_image_for(Isa::X86_64).expect("the §2.5.1 dev reservation opens");
        let linked = runtime.link(&rodata_fn).expect("the rodata body links");
        let executed = runtime
            .entry_handle(linked.symbol)
            .expect("the body published")
            .call_x86_64();
        assert_eq!(
            executed, 7,
            "the RIP-relative MOV loads the image-appended rodata"
        );
    }
}

/// The dialect's honest boundary: §2.5.3 defines no x86-64 encoders for
/// the GOT-indirect (`AdrpLdrGot`), branch (`B`), or `ADRP+ADD` forms —
/// the record kinds those relocations arrive in are refused with the same
/// [`Error::Layout`] the `LdrLit` rejection established, never a silently
/// wrong patch. The `Aarch64` dialect (the default) keeps its §2.5.3
/// forms: the x86-64-shaped 5-byte span is refused there (the trampoline
/// does not fit), and `RipRel` patches identically in both dialects.
#[test]
fn the_dialect_refuses_the_kinds_the_plan_gives_no_x86_64_encoder_for() {
    // The GOT-indirect, branch, and ADRP+ADD kinds under the x86-64 dialect.
    for (name, kind) in [
        ("AdrpLdrGot", RelocKind::AdrpLdrGot),
        ("B", RelocKind::B),
        ("AdrpAdd", RelocKind::AdrpAdd),
        ("LdrLit", RelocKind::LdrLit),
    ] {
        let key = Key::domain("smelt image w19 refused", &[name.as_bytes()]);
        let mut builder = IngotBuilder::new(key);
        builder.symbol(10);
        builder.code(&[0x90; 16]); // a body with room for any span
        builder.reloc(Reloc::new(0, kind, 11));
        let ingot = builder.finish().expect("the refused ingot builds");
        let mut image = Image::in_memory(small_plan())
            .expect("the plan fits")
            .with_isa(Isa::X86_64);
        image
            .link(&ingot)
            .expect_err("the kind with no §2.5.3 x86-64 encoder is refused");
    }

    // The default dialect is AArch64: its trampoline does not fit the
    // x86-64-shaped 5-byte span, and that refusal is honest too. The
    // callee binds first so the failure is the span overflow, not a
    // missing target.
    let callee = leaf_ingot(1, 42);
    let x86_caller = caller_ingot(2, 1);
    let mut default = Image::in_memory(small_plan()).expect("the plan fits");
    assert_eq!(
        default.isa(),
        Isa::Aarch64,
        "the image's dialect defaults to the plan's primary target"
    );
    default.link(&callee).expect("the callee binds");
    assert!(
        matches!(default.link(&x86_caller), Err(Error::Layout)),
        "the AArch64 trampoline refuses the 5-byte x86-64 call span"
    );

    // RipRel is the x86-64 form both dialects patch (the W16 fixtures'
    // cross-function call on this lane): identical CALL rel32 bytes.
    let direct = leaf_ingot(1, 42);
    let mut rip_code = Vec::with_capacity(11);
    rip_code.push(0xB8); // mov eax, imm32
    rip_code.extend_from_slice(&21_u32.to_le_bytes());
    rip_code.extend_from_slice(&[0x0F, 0x1F, 0x44, 0x00, 0x00]); // nop span
    rip_code.push(0xC3); // ret
    let rip_key = Key::domain("smelt image w19 riprel", &[&5_u64.to_le_bytes()]);
    let mut rip_builder = IngotBuilder::new(rip_key);
    rip_builder.symbol(5);
    rip_builder.code(&rip_code);
    rip_builder.reloc(Reloc::new(5, RelocKind::RipRel, 1));
    let rip_caller = rip_builder.finish().expect("the RipRel ingot builds");
    for isa in [Isa::Aarch64, Isa::X86_64] {
        let mut image = Image::in_memory(small_plan())
            .expect("the plan fits")
            .with_isa(isa);
        image.link(&direct).expect("the callee binds");
        let bound = image.link(&rip_caller).expect("the RipRel body links");
        let span = image
            .code_at(bound.slot_addr, bound.code_len)
            .expect("the linked slot reads");
        assert_eq!(
            span[5], 0xE8,
            "the RipRel site patches the CALL rel32 opcode in both dialects"
        );
    }
}

/// The §5 W19 planted mutation (the W16 control on the new dialect): the
/// caller re-linked with its relocation stripped — same compile key, same
/// code bytes, no §2.5.3 patch — keeps the reserved nop span and executes
/// the deterministic mismatch (21, not the clean link's 42).
// The §2.5.2 dual map is the Linux memfd two-mmap, and macOS with §5 W18's
// `mach_vm_remap` alias: the fixture executes only where its machine code executes,
// so the test is the §6 linux-x86-64 lane's (the repo's platform-gate
// convention, as in `m2_forge_real.rs`).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_skipped_reloc_executes_a_mismatch_on_the_x86_64_path() {
    let dir = scratch("control");
    let leaf = leaf_ingot(1, 42);
    let caller = caller_ingot(2, 1);
    let store = write_crate_store(&dir, "control", &[leaf, caller]);

    // The clean link publishes the caller through the patched CALL rel32.
    let mut clean = dev_image_for(Isa::X86_64).expect("the §2.5.1 dev reservation opens");
    let clean_link = link_crate_ingots(&store, &mut clean, "control").expect("the crate links");
    let call = &clean_link.bindings[1];
    let (caller_key, caller_symbol) = (call.key, call.binding.symbol);
    let (_, bytes) = store
        .get(&caller_key)
        .expect("the store probes")
        .expect("the caller's record is present");
    let clean_ingot = Ingot::from_bytes(&bytes).expect("the caller decodes");

    on_x86_64_linux! {
        assert_eq!(
            clean
                .entry_handle(caller_symbol)
                .expect("the caller published")
                .call_x86_64(),
            42,
            "the clean link executes the callee's answer"
        );
    }

    // The mutation: the caller re-links with every relocation stripped —
    // the record vouches for the same key, the code bytes are untouched,
    // the bug is the link step's.
    let mutated = {
        let mut stripped = IngotBuilder::new(caller_key);
        stripped.symbol(clean_ingot.header().symbol);
        stripped.code(clean_ingot.code());
        stripped.rodata(clean_ingot.rodata());
        stripped.unwind(clean_ingot.unwind());
        stripped.stackmap(clean_ingot.stackmap());
        stripped.flags(clean_ingot.header().flags);
        stripped.align_log2(clean_ingot.header().align_log2);
        stripped.finish().expect("the mutated ingot builds")
    };
    assert!(
        mutated.relocs().is_empty(),
        "the mutation drops every reloc"
    );

    let mut broken = dev_image_for(Isa::X86_64).expect("the mutated image opens");
    broken
        .link(&mutated)
        .expect("the mutated ingot links (nothing refuses the skip)");
    let mutated_binding = broken
        .binding(caller_symbol)
        .expect("the mutated caller bound");
    let mutated_span = broken
        .code_at(mutated_binding.slot_addr, mutated_binding.code_len)
        .expect("the mutated slot reads");
    assert_eq!(
        &mutated_span[5..10],
        &[0x0F, 0x1F, 0x44, 0x00, 0x00],
        "the skipped reloc leaves the reserved nop span unpatched"
    );

    // The executed answer leaves the clean link's 42: the mismatch detector
    // fires on the x86-64 path exactly as it does on the AArch64 one.
    on_x86_64_linux! {
        let observed = broken
            .entry_handle(caller_symbol)
            .expect("the mutated caller published")
            .call_x86_64();
        assert_ne!(
            observed, 42,
            "the skipped reloc changes the executed answer: the mismatch detector fires"
        );
        assert_eq!(
            observed, 21,
            "the unpatched body answers its own fallback value"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
