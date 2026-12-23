//! M3 `smelt-image` runtime acceptance tests.
//!
//! These pin the plan's §4.2 M3 milestone and gate, plus §2.5.1–§2.5.4, quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "**M3** `smelt-image` (in-memory image, dual-map W^X, AArch64/x86-64
//! >  patching, GOT release-store publish)" — Gate: "hot-patch soundness DST;
//! >  `run` output == `build` output for a fixture" (§4.2)
//!
//! > "1. Every cross-function/cross-crate reference goes through the **GOT**
//! >    (`ADRP+LDR+BR`), never a direct `BL` — a new call target appends one
//! >    GOT entry; callers unchanged." (§2.5.1 invariant 1)
//!
//! > "Write code via the RW view → `sys_icache_invalidate` (macOS) /
//! >  `__builtin___clear_cache` (Linux) over the range → **one release store**
//! >  of the GOT entry ... New code is reached only through the GOT, so the
//! >  release store is the single publication point; no reader sees a
//! >  half-patched function." (§2.5.4)
//!
//! > "GOT load at `pc` for entry `got_addr`: `adrp(x16,pc,got_addr)` +
//! >  `ldr(x16,x16,(got_addr&0xFFF)/8)` + `br(x16)`." (§2.5.3)
//!
//! > "If a function outgrows its slot, peregrine re-lays-out the image
//! >  (relocates the oversized function to a fresh slot, updates its GOT
//! >  entry, re-publishes)." (§2.5.5)
//!
//! The record half of M3 (IngotHeader/Reloc, the §2.5.3 encoders) is covered by
//! `m3_image.rs`; this file covers the runtime half: link, patch, publish,
//! hot-patch, and the soundness oracle.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::sync::Arc;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::thread;

use smelt_cas::{
    Error, ImagePlan, Ingot, IngotBuilder, Key, Reloc, RelocKind, Violation, aarch64, drive_image,
    hot_patch_schedule, planted_publish_reorder, x86_64,
};

/// The fixture symbol: every hot-patched version of the same "function" binds
/// it; the version byte inside the code is what identifies an observation.
const FIXTURE_SYMBOL: u64 = 0x5E17;

/// The fixture "function": `mov eax, imm32; ret` — the immediate is the
/// version byte, so every observation of executed output identifies the exact
/// code version it came from.
fn fixture(version: u32, key: &Key) -> Ingot {
    let imm = version.to_le_bytes();
    let mut builder = IngotBuilder::new(*key);
    builder.symbol(FIXTURE_SYMBOL);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("fixture ingot must build")
}

fn fixture_key(seed: u8) -> Key {
    Key::domain("smelt image fixture", &[&[seed]])
}

/// A small plan: three pages of slots, two of rodata, eight GOT entries.
fn small_plan() -> ImagePlan {
    ImagePlan {
        slots: 3 * 4096,
        rodata: 2 * 4096,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    }
}

#[test]
fn image_layout_reproduces_the_plan_dev_table() {
    // Plan §2.5.1: ".text slots 0x0000_0000 · 1 GiB | .rodata 0x4000_0000 ·
    // 512 MiB | GOT 0x6000_0000 · 64 MiB | .data/.bss 0x6400_0000 · 256 MiB |
    // unwind/stackmap 0x7400_0000 · 64 MiB".
    let plan = ImagePlan::dev();
    let layout = plan.layout();
    assert_eq!(layout.rodata_base, 0x4000_0000, ".rodata bumps past 1 GiB");
    assert_eq!(layout.got_base, 0x6000_0000, "GOT follows .rodata");
    assert_eq!(
        layout.data_base, 0x6400_0000,
        "the GOT region ends where the plan's .data begins"
    );
    assert_eq!(
        layout.unwind_base, 0x7400_0000,
        "unwind/stackmap follows .data/.bss"
    );
    assert_eq!(
        layout.total_bytes, 0x7800_0000,
        "the map ends where the plan's unwind/stackmap region does"
    );
}

#[test]
fn link_copies_code_and_publishes_the_entry_through_the_got() {
    // §2.5.6 "Link (dev)": memcpy code into the slot, patch, publish. The
    // entry is reached only through the GOT (§2.5.1 invariant 1), and the
    // linked slot must hold the ingot's code bytes verbatim.
    let mut image = smelt_cas::Image::in_memory(small_plan()).expect("image must map");
    let key = fixture_key(1);
    let ingot = fixture(42, &key);
    let code = ingot.code().to_vec();

    let binding = image.link(&ingot).expect("link must succeed");
    assert_eq!(binding.symbol, FIXTURE_SYMBOL);
    assert_eq!(binding.code_len, 6);
    assert_eq!(
        image.code_at(binding.slot_addr, code.len()).unwrap(),
        code.as_slice(),
        "the slot must hold the ingot's code bytes verbatim"
    );
    // §2.5.4: the release store is the single publication point.
    assert_eq!(
        image.entry(binding.symbol).unwrap(),
        binding.slot_addr,
        "the GOT entry must publish the slot address"
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn run_output_equals_build_output_for_a_fixture() {
    // §4.2 M3 gate: "`run` output == `build` output for a fixture". The built
    // ingot is linked into a dual-mapped W^X image and executed through the
    // GOT entry; the executed output must equal the value the built record
    // encodes.
    let mut image = smelt_cas::Image::dual_mapped(small_plan()).expect("dual map must succeed");
    let ingot = fixture(7, &fixture_key(7));
    let binding = image.link(&ingot).unwrap();
    let handle = Arc::new(image.entry_handle(binding.symbol).unwrap());
    let output = handle.call_x86_64();
    assert_eq!(
        output, 7,
        "executed output must equal the built fixture's value"
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn hot_patch_publishes_a_fresh_slot_and_callers_follow_the_got() {
    // §2.5.4 + §2.5.5: the patched version lands in a fresh slot, the GOT
    // entry is re-published, and callers (which hold only the GOT index) see
    // the new code without being re-patched. The old slot's bytes stay
    // intact — the dev image's code pages are never mutated in place.
    let mut image = smelt_cas::Image::dual_mapped(small_plan()).expect("dual map must succeed");
    let v1 = image.link(&fixture(1, &fixture_key(1))).unwrap();
    let handle = Arc::new(image.entry_handle(v1.symbol).unwrap());
    assert_eq!(handle.call_x86_64(), 1);

    let v2 = image
        .hot_patch(v1.symbol, &fixture(2, &fixture_key(1)))
        .unwrap();
    assert_ne!(
        v2.slot_addr, v1.slot_addr,
        "a hot patch must relocate to a fresh slot (§2.5.5)"
    );
    assert_eq!(
        v2.got_entry, v1.got_entry,
        "callers unchanged: the same GOT entry is re-published"
    );
    assert_eq!(image.entry(v1.symbol).unwrap(), v2.slot_addr);
    assert_eq!(
        image.code_at(v1.slot_addr, 6).unwrap()[1],
        1,
        "the old slot's bytes must be untouched"
    );
    assert_eq!(
        handle.call_x86_64(),
        2,
        "the caller must see the new version"
    );
}

#[test]
fn aarch64_call_and_got_relocs_patch_the_plan_trampolines() {
    // §2.5.1 invariant 1 + §2.5.3: a call is patched as the GOT-load
    // trampoline `adrp(x16,pc,got_addr) + ldr(x16,x16,(got_addr&0xFFF)/8) +
    // br(x16)`; a rodata reference is `adrp` + `add(rd, rd, target & 0xFFF)`.
    let mut image = smelt_cas::Image::in_memory(small_plan()).expect("image must map");
    let callee_key = fixture_key(2);
    let mut callee = IngotBuilder::new(callee_key);
    callee.symbol(0xAB);
    callee.code(&[0xC3]); // ret
    let callee = callee.finish().unwrap();
    let callee_binding = image.link(&callee).unwrap();

    let mut outbound_builder = IngotBuilder::new(fixture_key(3));
    outbound_builder.symbol(1);
    // 24 bytes of code: a GOT call at 0 (12 bytes), a rodata reference at 12
    // (8 bytes), and a direct branch at 20 (4 bytes).
    outbound_builder.code(&[0; 24]);
    outbound_builder.rodata(b"rodata!");
    outbound_builder.reloc(Reloc::new(0, RelocKind::Bl, 0xAB));
    outbound_builder.reloc(Reloc::new(12, RelocKind::RodataPtr, 0));
    outbound_builder.reloc(Reloc::new(20, RelocKind::B, 0xAB));
    let outbound = outbound_builder.finish().unwrap();
    let binding = image.link(&outbound).unwrap();

    // The callee's GOT entry address.
    let got_addr = smelt_cas::Image::got_base_of(&small_plan())
        + u64::try_from(callee_binding.got_entry).expect("entry fits u64") * 8;

    // The patched call site: exactly the plan's trampoline words.
    let site = image.code_at(binding.slot_addr, 24).unwrap();
    let word = |at: usize| u32::from_le_bytes([site[at], site[at + 1], site[at + 2], site[at + 3]]);
    let pc = binding.slot_addr;
    assert_eq!(
        word(0),
        aarch64::adrp(16, pc, got_addr),
        "adrp x16, got_addr"
    );
    assert_eq!(
        word(4),
        aarch64::ldr(16, 16, u32::try_from(got_addr & 0xFFF).unwrap_or(0) / 8),
        "ldr x16, [x16, #(got&0xFFF)/8]"
    );
    assert_eq!(word(8), aarch64::blr(16), "blr x16");

    // The rodata reference: adrp + add to the rodata address.
    let rod_addr = image.rodata_addr_of(&binding, 0).unwrap();
    assert_eq!(
        word(12),
        aarch64::adrp(8, pc + 12, rod_addr),
        "adrp x8, rodata page"
    );
    assert_eq!(
        word(16),
        aarch64::add(8, 8, u32::try_from(rod_addr & 0xFFF).unwrap_or(0)),
        "add x8, x8, #rodata&0xFFF"
    );

    // The direct branch lands on the callee's slot.
    assert_eq!(
        word(20),
        aarch64::b(pc + 20, callee_binding.slot_addr),
        "b to the bound slot"
    );
}

#[test]
fn ldr_lit_has_no_plan_encoder_and_is_rejected() {
    // §2.5.3 defines encoders for adrp/add/ldr/bl/b/br and the two x86-64
    // forms only. An `LdrLit` record claims a layout this seam does not
    // accept, and is reported, never silently patched.
    let mut image = smelt_cas::Image::in_memory(small_plan()).expect("image must map");
    let mut ingot = IngotBuilder::new(fixture_key(4));
    ingot.symbol(1);
    ingot.code(&[0; 8]);
    ingot.reloc(Reloc::new(0, RelocKind::LdrLit, 0));
    let ingot = ingot.finish().unwrap();
    assert_eq!(image.link(&ingot).unwrap_err(), Error::Layout);
}

#[test]
fn region_exhaustion_reports_full() {
    // §1.4 `smelt gc` and §2.5.1: a region that cannot hold the next slot
    // reports `Error::Full` instead of growing silently. Two 6-byte fixtures
    // round to two 16-byte slots; the plan has room for one.
    let plan = ImagePlan {
        slots: 16,
        rodata: 16,
        got_entries: 2,
        data: 64,
        unwind: 8192,
    };
    let mut image = smelt_cas::Image::in_memory(plan).expect("image must map");
    image
        .link(&fixture(1, &fixture_key(5)))
        .unwrap_or_else(|err| panic!("the first link must fit: {err:?}"));
    // The second version of the same symbol is a hot patch; its fresh slot
    // no longer fits the two-slot region.
    assert_eq!(
        image
            .hot_patch(FIXTURE_SYMBOL, &fixture(2, &fixture_key(5)))
            .unwrap_err(),
        Error::Full
    );
}

#[test]
fn hot_patch_soundness_schedule_is_clean() {
    // §4.2 M3 gate: "hot-patch soundness DST". The honest schedule — write,
    // then publish — never serves a version nobody published.
    let report = drive_image(&hot_patch_schedule());
    assert!(
        report.violations.is_empty(),
        "the honest publish ordering must report zero violations, got {:?}",
        report.violations
    );
}

#[test]
fn planted_publish_reorder_is_caught_as_wrong_bytes() {
    // §3.7: "Every invariant carries a planted-bug control beside it". With
    // the §2.5.4 ordering inverted (publish before write), the reader observes
    // a GOT entry whose slot holds no published version — WRONG_BYTES.
    let report = planted_publish_reorder();
    assert!(
        !report.violations.is_empty(),
        "publish-before-write must be caught"
    );
    assert!(
        report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::WrongBytes)),
        "the reordered publish must surface a WrongBytes violation"
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn concurrent_reader_never_observes_a_half_patched_function() {
    // §2.5.4: "no reader sees a half-patched function". A reader executes
    // through the GOT without any lock while a patcher re-publishes versions;
    // every observation must be one of the published versions.
    let mut image = smelt_cas::Image::dual_mapped(small_plan()).expect("dual map must succeed");
    let v1 = image.link(&fixture(1, &fixture_key(9))).unwrap();
    let handle = Arc::new(image.entry_handle(v1.symbol).unwrap());

    let reader = thread::spawn(move || {
        let mut seen = [0_u32; 2];
        for _ in 0..20_000 {
            let output = handle.call_x86_64();
            match output {
                1 => seen[0] += 1,
                2 => seen[1] += 1,
                other => panic!("reader observed version {other}: not a published version"),
            }
        }
        seen
    });
    for _ in 0..50 {
        image
            .hot_patch(v1.symbol, &fixture(2, &fixture_key(9)))
            .unwrap();
        image
            .hot_patch(v1.symbol, &fixture(1, &fixture_key(9)))
            .unwrap();
    }
    let seen = reader.join().expect("reader thread must not panic");
    assert!(
        seen[0] > 0 || seen[1] > 0,
        "the reader must have executed the image"
    );
}

#[test]
fn x86_64_rip_rel_patches_the_plan_call_encoding() {
    // §2.5.3: "CALL rel32: 0xE8 || le32(target-(pc+5))". A RipRel record is
    // patched as a direct call to the bound symbol's slot.
    let mut image = smelt_cas::Image::in_memory(small_plan()).expect("image must map");
    let mut callee = IngotBuilder::new(fixture_key(6));
    callee.symbol(0xCD);
    callee.code(&[0xC3]);
    let callee = callee.finish().unwrap();
    let callee_binding = image.link(&callee).unwrap();

    let mut outbound_builder = IngotBuilder::new(fixture_key(7));
    outbound_builder.symbol(1);
    outbound_builder.code(&[0; 8]);
    outbound_builder.reloc(Reloc::new(0, RelocKind::RipRel, 0xCD));
    let outbound = outbound_builder.finish().unwrap();
    let binding = image.link(&outbound).unwrap();

    let site = image.code_at(binding.slot_addr, 8).unwrap();
    assert_eq!(site[0], 0xE8);
    // rel32 = le32(target-(pc+5)), two's complement for the backward call.
    let rel = callee_binding.slot_addr.wrapping_sub(binding.slot_addr + 5);
    let expected = u32::try_from(rel & 0xFFFF_FFFF).unwrap_or(0).to_le_bytes();
    assert_eq!(
        &site[1..5],
        expected.as_slice(),
        "rel32 must reach the callee slot"
    );
    let _ = x86_64::call(0, 0);
}

#[test]
fn hot_patch_of_an_unbound_symbol_reports_conflict() {
    // Republishing under a symbol the image never bound is a disagreement
    // about an immutable record: Error::Conflict.
    let mut image = smelt_cas::Image::in_memory(small_plan()).expect("image must map");
    let ingot = fixture(1, &fixture_key(8));
    assert_eq!(image.hot_patch(0xFE, &ingot).unwrap_err(), Error::Conflict);
}
