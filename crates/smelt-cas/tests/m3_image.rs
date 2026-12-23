//! M3 `smelt-image` ingot record + relocation encoders acceptance tests.
//!
//! These pin the plan's §2.5.6 "Ingot record + zero-copy link" and §2.5.3
//! "Relocation patching — exact encodings" specs, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! §2.5.6:
//! > "#[repr(C)] struct IngotHeader {           // 128 bytes
//! >     magic:[u8;4],          // 0..4  "INGT"
//! >     version:u32,           // 4..8
//! >     key:[u8;32],           // 8..40  BLAKE3 compile-identity
//! >     symbol:u64,            // 40..48 stable symbol id (ICF/dedup)
//! >     code_len:u32,          // 48..52
//! >     reloc_count:u32,      // 52..56
//! >     rodata_len:u32,        // 56..60
//! >     unwind_len:u32,       // 60..64
//! >     stackmap_len:u32,     // 64..68
//! >     flags:u32,             // 68..72  tier|pic|panic
//! >     code_off:u32,          // 72..76
//! >     reloc_off:u32,         // 76..80
//! >     rodata_off:u32,        // 80..84
//! >     unwind_off:u32,        // 84..88
//! >     stackmap_off:u32,      // 88..92
//! >     align_log2:u32,        // 92..96
//! >     _reserved:[u8;32],     // 96..128
//! > }
//! > #[repr(C)] struct Reloc {                 // 16 bytes, sorted by code_off
//! >     code_off:u32,          // 0..4
//! >     kind:u8,               // 4      AdrpAdd|AdrpLdrGot|Bl|B|LdrLit|RipRel|RodataPtr
//! >     _pad:[u8;3],           // 5..8
//! >     target:u64,            // 8..16  symbol id | rodata offset | addend
//! > }"
//!
//! §2.5.3:
//! > "AArch64 (assert these base words in tests):
//! > fn adrp(rd:u32, pc:u64, target:u64)->u32 { ... (1<<31)|(lo<<29)|(0b10000<<24)|(hi<<5)|rd }
//! > fn add(rd:u32, rn:u32, imm12:u32)->u32 { 0x9100_0000|(imm12<<10)|(rn<<5)|rd }
//! > fn ldr(rt:u32, rn:u32, imm12:u32)->u32 { 0xF940_0000|(imm12<<10)|(rn<<5)|rt }
//! > fn bl(pc:u64,t:u64)->u32 { 0x9400_0000|(((t as i64-pc as i64)>>2) as u32 & 0x3FF_FFFF) }
//! > fn b (pc:u64,t:u64)->u32 { 0x1400_0000|(((t as i64-pc as i64)>>2) as u32 & 0x3FF_FFFF) }
//! > fn br(rn:u32)->u32 { 0xD61F_0000|(rn<<5) }
//! > x86-64 RIP-relative:
//! > - `CALL rel32`: `0xE8 || le32(target-(pc+5))`.
//! > - `MOV r64,[RIP+disp32]`: `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))`."

use smelt_cas::{
    CompileId, Ingot, IngotBuilder, IngotHeader, MemoryStore, Panic, Producer, Reloc, RelocKind,
    Store, Tag, Target, Tier, compile_key,
};

/// A throwaway compile identity whose derived key seeds an ingot.
fn compile_id(seed: u8) -> CompileId {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    CompileId::from_bytes(raw)
}

#[test]
fn ingot_header_and_reloc_have_the_plan_layout() {
    // Plan §2.5.6: "IngotHeader { // 128 bytes ... }" and "Reloc { // 16 bytes }".
    assert_eq!(
        std::mem::size_of::<IngotHeader>(),
        128,
        "IngotHeader is 128 bytes"
    );
    assert_eq!(std::mem::size_of::<Reloc>(), 16, "Reloc is 16 bytes");
    // The plan's field offsets are load-bearing for zero-copy cast_ref linking.
    assert_eq!(std::mem::offset_of!(IngotHeader, magic), 0);
    assert_eq!(std::mem::offset_of!(IngotHeader, version), 4);
    assert_eq!(std::mem::offset_of!(IngotHeader, key), 8);
    assert_eq!(std::mem::offset_of!(IngotHeader, symbol), 40);
    assert_eq!(std::mem::offset_of!(IngotHeader, code_len), 48);
    assert_eq!(std::mem::offset_of!(IngotHeader, reloc_count), 52);
    assert_eq!(std::mem::offset_of!(IngotHeader, rodata_len), 56);
    assert_eq!(std::mem::offset_of!(IngotHeader, unwind_len), 60);
    assert_eq!(std::mem::offset_of!(IngotHeader, stackmap_len), 64);
    assert_eq!(std::mem::offset_of!(IngotHeader, flags), 68);
    assert_eq!(std::mem::offset_of!(IngotHeader, code_off), 72);
    assert_eq!(std::mem::offset_of!(IngotHeader, reloc_off), 76);
    assert_eq!(std::mem::offset_of!(IngotHeader, rodata_off), 80);
    assert_eq!(std::mem::offset_of!(IngotHeader, unwind_off), 84);
    assert_eq!(std::mem::offset_of!(IngotHeader, stackmap_off), 88);
    assert_eq!(std::mem::offset_of!(IngotHeader, align_log2), 92);
    assert_eq!(std::mem::offset_of!(IngotHeader, reserved), 96);
    assert_eq!(std::mem::offset_of!(Reloc, code_off), 0);
    assert_eq!(std::mem::offset_of!(Reloc, kind), 4);
    assert_eq!(std::mem::offset_of!(Reloc, target), 8);
}

#[test]
fn aarch64_encoders_match_the_plan_base_words() {
    // Plan §2.5.3: "AArch64 (assert these base words in tests)".
    use smelt_cas::aarch64;

    // ADRP Xd: base 0x9000_0000; the plan's (1<<31)|(0b10000<<24) skeleton.
    // rd=0, pc=0x4000_0000, target=0x4000_1000 ⇒ imm = ((0x40001000&!0xfff) -
    // (0x40000000&!0xfff))>>12 = 1; lo=1, hi=0 ⇒ 0x90000000 | (1<<29) = 0x20000000
    // | base ⇒ 0xB0000000.
    assert_eq!(aarch64::adrp(0, 0x4000_0000, 0x4000_1000), 0xB000_0000);
    // The 21-bit immediate, not 15 bits: a target far from the pc (the dev
    // plan's GOT at 0x6000_0000 from a slot near zero) keeps its high
    // immhi bits. A 0x7FFF mask encoded page 0 here and the W55 chained
    // add crashed on the GOT read.
    assert_eq!(aarch64::adrp(16, 0x2A0, 0x6000_0010), 0x9030_0010);

    // ADD imm: 0x9100_0000|(imm12<<10)|(rn<<5)|rd — rd=0,rn=1,imm12=0x42.
    assert_eq!(
        aarch64::add(0, 1, 0x42),
        0x9100_0000 | (0x42 << 10) | (1 << 5)
    );

    // LDR Xt,[Xn,#imm12*8]: 0xF940_0000|(imm12<<10)|(rn<<5)|rt — rt=2,rn=3,imm12=8.
    assert_eq!(
        aarch64::ldr(2, 3, 8),
        0xF940_0000 | (8 << 10) | (3 << 5) | 2
    );

    // BL: 0x9400_0000|(offset>>2 & 0x3FF_FFFF) — pc=0x1000, target=0x1100 ⇒ +0x100 ⇒ +64 words.
    assert_eq!(
        aarch64::bl(0x1000, 0x1100),
        0x9400_0000 | u32::try_from(0x1100_u64.wrapping_sub(0x1000) >> 2 & 0x3FF_FFFF).unwrap_or(0)
    );

    // B: 0x1400_0000|(offset>>2 & 0x3FF_FFFF) — pc=0x2000, target=0x1FF0 ⇒ -0x10 ⇒ -4 words.
    assert_eq!(
        aarch64::b(0x2000, 0x1FF0),
        0x1400_0000 | u32::try_from(0x1FF0_u64.wrapping_sub(0x2000) >> 2 & 0x3FF_FFFF).unwrap_or(0)
    );

    // BR Xn: 0xD61F_0000|(rn<<5) — rn=16.
    assert_eq!(aarch64::br(16), 0xD61F_0000 | (16 << 5));
}

#[test]
fn x86_64_encoders_match_the_plan_byte_layout() {
    // Plan §2.5.3:
    // > "CALL rel32: 0xE8 || le32(target-(pc+5))".
    // > "MOV r64,[RIP+disp32]: REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))".
    use smelt_cas::x86_64;

    // CALL rel32, pc=0x1000, target=0x1230 ⇒ disp = 0x1230 - 0x1005 = 0x22B.
    let call = x86_64::call(0x1000, 0x1230);
    assert_eq!(call[0], 0xE8);
    assert_eq!(&call[1..5], (0x1230_u32.wrapping_sub(0x1005)).to_le_bytes());

    // MOV rax,[RIP+disp32], pc=0x2000, target=0x2030 ⇒ disp = 0x2030 - 0x2007 = 0x29.
    // reg=0 (rax) ⇒ ModRM = (00<<6)|(0<<3)|(0b101) = 0x05; REX.W = 0x48.
    let mov = x86_64::load_rip(0, 0x2000, 0x2030);
    assert_eq!(mov[0], 0x48); // REX.W
    assert_eq!(mov[1], 0x8B);
    assert_eq!(mov[2], 0x05); // ModRM(00, reg=0, rm=101)
    assert_eq!(&mov[3..7], (0x2030_u32.wrapping_sub(0x2007)).to_le_bytes());
}

#[test]
fn ingot_round_trips_through_the_cas_under_its_compile_key() {
    // Plan §2.5.6: an ingot is "emitted into the CAS (§2.5.6)" — a CAS record
    // under Tag::Ingot, keyed by the compile_key (§2.4.2). The M2 content-key
    // seam and the M3 ingot seam compose: build an ingot, store it, reopen it
    // byte-identical, and verify its key is the compile key.
    let id = compile_id(7);
    let key = compile_key(
        &id,
        Tier::Dev,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    );

    let mut builder = IngotBuilder::new(key);
    builder.symbol(0x1234);
    // A 4-byte BR X16 fragment: 0xD61F_0200 little-endian.
    builder.code(&[0x00, 0x02, 0x1F, 0xD6]);
    builder.rodata(b"hello");
    // One call reloc at code_off 0 targeting symbol 0xAB.
    builder.reloc(Reloc::new(0, RelocKind::Bl, 0xAB));

    let ingot = builder.finish().unwrap();
    assert_eq!(ingot.header().key, *key.as_bytes());
    assert_eq!(ingot.header().code_len, 4);
    assert_eq!(ingot.header().rodata_len, 5);
    assert_eq!(ingot.header().reloc_count, 1);
    assert_eq!(ingot.relocs().len(), 1);
    assert_eq!(ingot.relocs()[0].kind_enum(), Some(RelocKind::Bl));

    // Round-trip through the CAS: the ingot bytes reopen byte-identical.
    let bytes = ingot.to_bytes();
    let mut store = MemoryStore::new();
    store.insert(key, Tag::Ingot.pack(false), &bytes).unwrap();
    store.commit().unwrap();

    let (_tag, fetched) = store.get(&key).unwrap().unwrap();
    assert_eq!(fetched, bytes, "the ingot must reopen byte-identical");
    let reopened = Ingot::from_bytes(&fetched).unwrap();
    assert_eq!(reopened.header(), ingot.header());
    assert_eq!(reopened.code(), ingot.code());
    assert_eq!(reopened.rodata(), ingot.rodata());
    assert_eq!(reopened.relocs(), ingot.relocs());
}
