//! Forge `-O0` emitter acceptance tests.
//!
//! These pin the plan's §2.4.3 "Forge SSA emitter, two opt levels" `-O0`
//! bullet, quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "-O0 (dev): MIR → Forge SSA IR (32-byte insts, u32 handles) → isel →
//! >  regalloc → direct encoding. ~30–50 µs/function. No assembler, no
//! >  textual round-trip."
//!
//! together with §4.2's M2 deliverable, which names the emitter outright:
//!
//! > "**M2** `smelt-driver` (worker pool, FileLoader VFS, MetadataLoader
//! >  bridge, memfd incremental) + `smelt-codegen` (content-key, Forge
//! >  `-O0`)"
//!
//! The first test pins the IR's shape — "(32-byte insts, u32 handles)" —
//! because every later stage reads and writes that shape. The next tests
//! walk the pipeline end to end: `isel` picks machine encodings for both
//! plan targets, `regalloc` binds SSA handles to physical registers over
//! last-use live ranges, and `emit` writes the encodings straight into an
//! [`Ingot`](smelt_cas::Ingot) — the "no assembler, no textual
//! round-trip" clause is pinned by comparing emitted bytes against the
//! §2.5.3 encoders and the asserted subset base words, never through any
//! text form. Determinism is §3.6 invariant 3 ("build twice → same
//! bytes"), the SSA verifier and the register allocator carry the §3.7
//! planted-bug controls, and the last tests link a forged ingot into the
//! §2.5 image so the GOT-trampoline span, the reloc table, and the
//! release-store publish are proven against the real runtime, not a mock.
//!
//! Producing the normalized MIR body from live rustc is the nightly
//! `rustc_middle` work of the backend (the same deferral `testsel.rs`
//! documents for `CodeId`); this pins everything from that body onward.

use smelt_cas::{
    Body, CALLED_SYMBOL, CompileId, ForgeReport, ForgeViolation, INST_BYTES, ImagePlan, Ingot,
    IngotBuilder, Inst, Key, Op, Panic, Producer, REGISTERS, Reloc, RelocKind, Target, Tier,
    aarch64, compile_key, drive_forge, drive_forge_lever, emit, forge_schedule,
    planted_dangling_handle, planted_double_assign, planted_read_before_def,
    planted_register_overwrite, regalloc, verify, x86_64,
};

/// The fixture caller's own symbol — distinct from `CALLED_SYMBOL`, which
/// names the callee the call relocation targets.
const CALLER_SYMBOL: u64 = 0x5E18;

/// The fixture compile identity: 32 stable bytes a caller derives from the
/// normalized MIR body.
fn fixture_id(seed: u8) -> CompileId {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    CompileId::from_bytes(raw)
}

/// Emit the fixture for a target with the fixture identity.
fn emit_fixture(target: Target) -> Ingot {
    emit(
        &forge_schedule(),
        &fixture_id(7),
        Tier::Dev,
        CALLER_SYMBOL,
        target,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the fixture body must emit")
}

/// The code bytes as little-endian `AArch64` words.
fn words(code: &[u8]) -> Vec<u32> {
    let (chunks, rest) = code.as_chunks::<4>();
    assert!(rest.is_empty(), "AArch64 code is whole words");
    chunks.iter().map(|w| u32::from_le_bytes(*w)).collect()
}

/// The §2.5.3 trampoline the image writes at an `AdrpLdrGot` call site.
fn trampoline(site: u64, got_addr: u64) -> [u8; 12] {
    let mut bytes = [0_u8; 12];
    bytes[0..4].copy_from_slice(&aarch64::adrp(16, site, got_addr).to_le_bytes());
    bytes[4..8].copy_from_slice(
        &aarch64::ldr(16, 16, u32::try_from((got_addr & 0xFFF) / 8).unwrap_or(0)).to_le_bytes(),
    );
    bytes[8..12].copy_from_slice(&aarch64::blr(16).to_le_bytes());
    bytes
}

#[test]
fn the_ssa_ir_is_32_byte_instructions_with_u32_handles() {
    // §2.4.3: "MIR → Forge SSA IR (32-byte insts, u32 handles)". The
    // instruction is a fixed 32-byte record and every value it reads or
    // writes is a u32 handle, so the backend can move bodies as flat
    // `Pod` slices exactly like the ingot header.
    assert_eq!(INST_BYTES, 32);
    assert_eq!(std::mem::size_of::<Inst>(), INST_BYTES);
    assert_eq!(std::mem::offset_of!(Inst, op), 0);
    assert_eq!(std::mem::offset_of!(Inst, block), 4);
    assert_eq!(std::mem::offset_of!(Inst, imm), 8);
    assert_eq!(std::mem::offset_of!(Inst, dst), 16);
    assert_eq!(std::mem::offset_of!(Inst, a), 20);
    assert_eq!(std::mem::offset_of!(Inst, b), 24);
    assert_eq!(std::mem::offset_of!(Inst, aux), 28);

    // Handles are u32s the body hands out monotonically; the first two of
    // an arity-2 body are the incoming arguments.
    let mut body = Body::new(2);
    let c = body.push(Inst::const_(0, 41));
    let sum = body.push(Inst::add(0, 0, c));
    body.push(Inst::ret(0, sum));
    assert_eq!(sum, 3, "arity-2 args occupy handles 0 and 1");
    assert_eq!(sum, u32::from_ne_bytes(u32::to_ne_bytes(sum)));

    // The op set round-trips through its u32 discriminant, and unknown
    // codes are rejected — the same discipline as `RelocKind`.
    for op in [
        Op::Nop,
        Op::Const,
        Op::Add,
        Op::Sub,
        Op::Mul,
        Op::CmpLt,
        Op::Load,
        Op::Store,
        Op::Check,
        Op::Call,
        Op::Br,
        Op::Bz,
        Op::Ret,
    ] {
        assert_eq!(Op::from_code(op.code()), Some(op));
    }
    assert!(Op::from_code(99).is_none());
}

#[test]
fn the_o0_pipeline_encodes_the_body_directly() {
    // §2.4.3: "MIR → Forge SSA IR … → isel → regalloc → direct encoding".
    // The emitter consumes the SSA body and produces machine code in an
    // ingot — no assembler, no textual form in between.
    let forged = emit_fixture(Target::LinuxArm64);

    // The ingot is keyed by the §2.4.2 compile key with the entry symbol
    // folded beside it (W55's record-key derivation — the emit walk
    // stores under the same fold).
    let expected_key = smelt_cas::ingot_record_key(
        compile_key(
            &fixture_id(7),
            Tier::Dev,
            Target::LinuxArm64,
            Panic::Unwind,
            Producer::new(1),
        ),
        CALLER_SYMBOL,
    );
    assert_eq!(forged.header().key, *expected_key.as_bytes());
    assert_eq!(forged.header().symbol, CALLER_SYMBOL);

    // Every SSA op became machine words: the code length divides by 4 and
    // the body's 14 instructions each contributed at least one word.
    let code = forged.code();
    assert_eq!(code.len() % 4, 0, "AArch64 code is whole words");
    assert!(code.len() >= 14 * 4, "every inst contributed words");

    // Prologue: the two incoming args (x0, x1) are moved out of the call
    // argument registers into their allocated registers (x2, x3) —
    // `MOV Xd, Xm` = `ORR Xd, XZR, Xm`, base word `0xAA000000`.
    let word = u32::from_le_bytes(code[0..4].try_into().expect("4 bytes"));
    assert_eq!(word, 0xAA00_0000 | (31 << 5) | 2, "ORR x2, xzr, x0");
    let word = u32::from_le_bytes(code[4..8].try_into().expect("4 bytes"));
    assert_eq!(
        word,
        0xAA00_0000 | (1 << 16) | (31 << 5) | 3,
        "ORR x3, xzr, x1"
    );

    // The call site reserves the §2.5.3 GOT-trampoline span as nops and
    // records one `AdrpLdrGot` relocation naming the callee symbol.
    let relocs = forged.relocs();
    assert_eq!(relocs.len(), 1, "one cross-function call");
    let call_reloc = &relocs[0];
    assert_eq!(
        call_reloc.kind_enum(),
        Some(smelt_cas::RelocKind::AdrpLdrGot)
    );
    assert_eq!(call_reloc.target, 0x5E17);
    let span = &code[usize::try_from(call_reloc.code_off).expect("fits usize")
        ..usize::try_from(call_reloc.code_off).expect("fits usize") + 12];
    let nop = 0xD503_201F_u32.to_le_bytes();
    let nops: Vec<u8> = nop.iter().copied().chain(nop).chain(nop).collect();
    assert_eq!(span, nops.as_slice(), "the span is three nop words");

    // The intra-body control flow is encoded position-independently: the
    // `Bz` into block 2 and the `Ret`s carry their offsets in the words
    // themselves, so no relocation is needed for them.
    assert_eq!(forged.rodata().len(), 0, "no rodata in this body");
}

#[test]
fn the_isel_subset_asserts_its_base_words() {
    // §2.5.3 pins the reloc encoders ("assert these base words in tests");
    // the -O0 ISA subset follows the same discipline. Each single-op body
    // emits exactly the asserted word, so a wrong base word fails here and
    // not at link time on the target.
    let id = fixture_id(1);

    // `Const`: `MOVZ Xd, #imm16` base `0xD2800000` for a 16-bit immediate.
    let mut body = Body::new(0);
    let c = body.push(Inst::const_(0, 41));
    body.push(Inst::ret(0, c));
    let code = emit(
        &body,
        &id,
        Tier::Dev,
        1,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("emits")
    .code()
    .to_vec();
    let got = words(&code);
    assert_eq!(
        got,
        vec![
            0xD280_0000 | (41 << 5) | 2,         // MOVZ x2, #41
            0xAA00_0000 | (2 << 16) | (31 << 5), // ORR x0, xzr, x2
            0xD65F_03C0,                         // RET x30
        ]
    );

    // `Add`: shifted-register form, base `0x8B000000`. Args arrive in
    // x0/x1 and move to x2/x3; the sum allocates the next free register
    // (x4), so `Add(arg0, arg1)` is `ADD x4, x2, x3`.
    let mut body = Body::new(2);
    let sum = body.push(Inst::add(0, 0, 1));
    body.push(Inst::ret(0, sum));
    let code = emit(
        &body,
        &id,
        Tier::Dev,
        1,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("emits")
    .code()
    .to_vec();
    let got = words(&code);
    assert_eq!(
        got,
        vec![
            0xAA00_03E2,                            // ORR x2, xzr, x0
            0xAA01_03E3,                            // ORR x3, xzr, x1
            0x8B00_0000 | (3 << 16) | (2 << 5) | 4, // ADD x4, x2, x3
            0xAA00_0000 | (4 << 16) | (31 << 5),    // ORR x0, xzr, x4
            0xD65F_03C0,                            // RET x30
        ]
    );

    // `CmpLt`: `SUBS XZR, Xa, Xb` (base `0xEB000000`) then
    // `CSINC Xd, XZR, XZR, GE` (base `0x9A800000`) — the CSET form.
    let mut body = Body::new(2);
    let lt = body.push(Inst::cmp_lt(0, 0, 1));
    body.push(Inst::ret(0, lt));
    let code = emit(
        &body,
        &id,
        Tier::Dev,
        1,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("emits")
    .code()
    .to_vec();
    let got = words(&code);
    assert_eq!(
        got,
        vec![
            0xAA00_03E2,                                                        // ORR x2, xzr, x0
            0xAA01_03E3,                                                        // ORR x3, xzr, x1
            0xEB00_0000 | (3 << 16) | (2 << 5) | 31,                            // CMP x2, x3
            0x9A80_0000 | (31 << 16) | (0xA << 12) | (1 << 10) | (31 << 5) | 4, // CSET x4, lt
            0xAA00_0000 | (4 << 16) | (31 << 5),                                // ORR x0, xzr, x4
            0xD65F_03C0,                                                        // RET x30
        ]
    );
}

#[test]
fn branches_encode_position_independently() {
    // Intra-body control flow is direct-position encoding: `CBZ` for the
    // zero-branch, `B` for the jump, both carrying their imm fields — no
    // relocation, because a slot placement moves every instruction by the
    // same base. A backward `Br` exercises the negative offset.
    let id = fixture_id(2);

    let mut body = Body::new(1);
    body.push(Inst::br(0, 1)); // forward
    body.push(Inst::ret(1, 0)); // block 1: return arg0
    let code = emit(
        &body,
        &id,
        Tier::Dev,
        1,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("emits")
    .code()
    .to_vec();
    let got = words(&code);
    // Prologue (arg0 → x2), B to the next word, then ORR x0 + RET.
    assert_eq!(got[0], 0xAA00_0000 | (31 << 5) | 2);
    assert_eq!(
        got[1],
        aarch64::b(4, 8),
        "B from the second word to the third"
    );
    assert_eq!(got[2], 0xAA00_0000 | (2 << 16) | (31 << 5));
    assert_eq!(got[3], 0xD65F_03C0);

    let mut body = Body::new(0);
    body.push(Inst::const_(0, 0)); // block 0
    body.push(Inst::br(0, 2)); // block 0: forward jump over block 1
    body.push(Inst::br(1, 0)); // block 1: backward jump to block 0
    body.push(Inst::ret(2, 0)); // block 2: return zero
    let code = emit(
        &body,
        &id,
        Tier::Dev,
        1,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("emits")
    .code()
    .to_vec();
    let got = words(&code);
    assert_eq!(got[0], 0xD280_0000 | 2, "MOVZ x2, #0");
    assert_eq!(got[2], aarch64::b(8, 0), "B backwards to the first word");

    // A zero-branch: `CBZ Xt, label` (base `0xB4000000`).
    let mut body = Body::new(1);
    body.push(Inst::bz(0, 0, 1));
    body.push(Inst::ret(1, 0));
    let code = emit(
        &body,
        &id,
        Tier::Dev,
        1,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("emits")
    .code()
    .to_vec();
    let got = words(&code);
    assert_eq!(got[0], 0xAA00_0000 | (31 << 5) | 2);
    assert_eq!(got[1], 0xB400_0000 | (1 << 5) | 2, "CBZ x2, +1 word");
}

#[test]
fn the_x86_64_target_encodes_the_call_through_rip_rel() {
    // §2.5.3 x86-64: "CALL rel32: 0xE8 || le32(target-(pc+5))" — the image
    // patches the five reserved bytes at the call site, so the emitter
    // leaves five nops and one `RipRel` relocation naming the callee.
    let forged = emit_fixture(Target::LinuxX86_64);
    let relocs = forged.relocs();
    assert_eq!(relocs.len(), 1, "one cross-function call");
    assert_eq!(relocs[0].kind_enum(), Some(smelt_cas::RelocKind::RipRel));
    assert_eq!(relocs[0].target, 0x5E17);
    let at = usize::try_from(relocs[0].code_off).expect("fits usize");
    assert_eq!(&forged.code()[at..at + 5], &[0x90; 5], "five reserved nops");

    // The W53 SysV prologue: the four callee-saved pushes first (rbx, rbp,
    // r12, r13 — 6 bytes the composed CFI names), then the arriving args
    // (rdi, rsi) move into allocated registers: `MOV r/m64, r64` = REX.W
    // `89 /r`, base `0x48 0x89`.
    let code = forged.code();
    assert_eq!(
        &code[0..6],
        &[0x53, 0x55, 0x41, 0x54, 0x41, 0x55],
        "the four callee-saved pushes open the prologue"
    );
    assert_eq!(&code[6..9], &[0x48, 0x89, 0xFB], "mov rbx, rdi (arg0)");
    assert_eq!(&code[9..12], &[0x48, 0x89, 0xF5], "mov rbp, rsi (arg1)");
}

#[test]
fn regalloc_honors_liveness_and_pins_args() {
    // §2.4.3 "→ regalloc →": the allocator binds handles to the 8
    // allocatable registers over last-use live ranges. Two values that are
    // live at the same instruction never share a register, incoming args
    // are ordinary (movable) values, and the fixture fits without
    // pressure.
    let body = forge_schedule();
    let alloc = regalloc(&body);
    assert!(
        alloc.violations.is_empty(),
        "the fixture fits in 8 registers"
    );
    assert!(alloc.pressure() <= REGISTERS);
    assert_eq!(alloc.reg_of(0), Some(0), "arg0 allocated like any value");
    assert_eq!(alloc.reg_of(1), Some(1), "arg1 allocated like any value");

    // Re-implement the liveness rule independently: compute each handle's
    // [def, last-use] range from the body (args live from the prologue),
    // then assert no register is bound to two handles whose ranges
    // overlap — the property a real allocator must hold.
    let values = usize::try_from(body.values()).expect("fits usize");
    let mut def_at = vec![0_usize; values];
    let mut last_use = vec![0_usize; values];
    for (position, inst) in body.insts().iter().enumerate() {
        let op = inst.op_enum().expect("fixture ops decode");
        if op.reads_a() {
            last_use[usize::try_from(inst.a).expect("fits usize")] = position;
        }
        if op.reads_b() {
            last_use[usize::try_from(inst.b).expect("fits usize")] = position;
        }
        if let Some(dst) = inst.defines() {
            def_at[usize::try_from(dst).expect("fits usize")] = position;
            last_use[usize::try_from(dst).expect("fits usize")] =
                last_use[usize::try_from(dst).expect("fits usize")].max(position);
        }
    }
    for first in 0..values {
        for second in first + 1..values {
            let overlap = def_at[second] <= last_use[first] && def_at[first] <= last_use[second];
            assert!(
                !(overlap
                    && alloc.reg_of(u32::try_from(first).expect("fits u32"))
                        == alloc.reg_of(u32::try_from(second).expect("fits u32"))
                    && alloc
                        .reg_of(u32::try_from(first).expect("fits u32"))
                        .is_some()),
                "handles {first} and {second} overlap but share a register"
            );
        }
    }

    // The honest drive is clean, and its reported allocation matches.
    let report = drive_forge(&forge_schedule(), Target::LinuxArm64);
    assert_eq!(report.violations, Vec::new());
    assert_eq!(report.pressure, alloc.pressure());
}

#[test]
fn the_same_body_emits_byte_identical_ingots() {
    // §3.6 invariant 3: "Determinism: build twice → same bytes". The -O0
    // pipeline is a pure function of (body, identity, target, panic,
    // producer) — the same inputs emit byte-identical ingots, and any key
    // input moves the record key.
    let first = emit_fixture(Target::LinuxArm64);
    let second = emit_fixture(Target::LinuxArm64);
    assert_eq!(first.to_bytes(), second.to_bytes());

    // A different panic strategy changes the key but not the code.
    let aborted = emit(
        &forge_schedule(),
        &fixture_id(7),
        Tier::Dev,
        CALLED_SYMBOL,
        Target::LinuxArm64,
        Panic::Abort,
        Producer::new(1),
    )
    .expect("emits");
    assert_ne!(aborted.header().key, first.header().key);
    assert_eq!(
        aborted.code(),
        first.code(),
        "panic is a key input, not code"
    );
}

#[test]
fn ssa_verification_catches_the_planted_bodies() {
    // §3.7: "Every concurrent/durable component … carries a planted-bug
    // control". The SSA verifier's three plants each break one rule and
    // must be caught; the honest fixture verifies clean.
    let honest = verify(&forge_schedule());
    assert_eq!(honest, Vec::new());

    let planted = planted_read_before_def();
    assert_eq!(
        planted,
        vec![ForgeViolation::ReadBeforeDef],
        "an operand defined later must be caught"
    );

    let planted = planted_double_assign();
    assert_eq!(
        planted,
        vec![ForgeViolation::DoubleAssign],
        "a handle assigned twice must be caught"
    );

    let planted = planted_dangling_handle();
    assert_eq!(
        planted,
        vec![ForgeViolation::DanglingHandle],
        "an operand with no definition must be caught"
    );
}

#[test]
fn a_register_overwrite_is_caught() {
    // §3.7 planted control: with liveness ignored the allocator hands two
    // simultaneously-live values the same register; the oracle's
    // liveness-overlap check must catch it. The honest allocation is
    // clean on the same body.
    let planted = planted_register_overwrite();
    assert_eq!(
        planted.violations,
        vec![ForgeViolation::RegisterOverwrite],
        "the planted overwrite must be caught, not served"
    );

    let honest = drive_forge_lever(planted.body(), Target::LinuxArm64, false);
    assert_eq!(
        honest.violations,
        Vec::new(),
        "the honest allocation is clean"
    );
}

#[test]
fn the_forged_ingot_links_into_the_image_and_publishes_through_the_got() {
    // §2.5.1 invariant 1: "Every cross-function/cross-crate reference goes
    // through the GOT (ADRP+LDR+BR), never a direct BL". The emitter
    // reserves the trampoline span; the §2.5 image writes the trampoline
    // at link and publishes the entry with the §2.5.4 release store —
    // proven here against the real runtime.
    let plan = ImagePlan {
        slots: 64 * 1024,
        rodata: 4 * 1024,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    };
    let mut image = smelt_cas::Image::in_memory(plan).expect("plan fits");

    let mut builder = IngotBuilder::new(Key::of(b"callee"));
    builder.symbol(0x5E17);
    builder.code(&0xD65F_03C0_u32.to_le_bytes());
    let callee = builder.finish().expect("callee ingot");
    let callee_binding = image.link(&callee).expect("callee links");
    let got_addr = smelt_cas::Image::got_base_of(&plan) + callee_binding.got_entry as u64 * 8;

    let forged = emit_fixture(Target::LinuxArm64);
    let binding = image.link(&forged).expect("the forged ingot links");
    assert_ne!(binding.slot_addr, callee_binding.slot_addr, "fresh slot");

    // The trampoline stands where the nops were, naming the callee's GOT
    // entry — the §2.5.3 encoding, written by the link, not by us.
    let call_off = usize::try_from(forged.relocs()[0].code_off).expect("fits usize");
    let site_addr = binding.slot_addr + call_off as u64;
    let expected = trampoline(site_addr, got_addr);
    assert_eq!(
        image.code_at(site_addr, 12).expect("in range"),
        expected,
        "the link wrote the §2.5.3 GOT trampoline into the reserved span"
    );
    assert_eq!(
        image.entry(CALLED_SYMBOL).expect("bound"),
        callee_binding.slot_addr,
        "the callee entry still publishes its own slot"
    );
    assert_eq!(
        image.entry(binding.symbol).expect("bound"),
        binding.slot_addr
    );

    // Hot-patch the same symbol with a re-emitted body: a fresh slot, the
    // SAME GOT entry re-published (§2.5.4, §2.5.5).
    let patched = emit(
        &forge_schedule(),
        &fixture_id(8),
        Tier::Dev,
        CALLER_SYMBOL,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("emits");
    let repatched = image.hot_patch(CALLER_SYMBOL, &patched).expect("patches");
    assert_eq!(
        repatched.got_entry, binding.got_entry,
        "same entry re-published"
    );
    assert_ne!(
        repatched.slot_addr, binding.slot_addr,
        "fresh slot per version"
    );
}

#[test]
fn the_x86_forged_ingot_links_and_the_call_is_patched_in_place() {
    let mut image = smelt_cas::Image::in_memory(ImagePlan {
        slots: 64 * 1024,
        rodata: 4 * 1024,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    })
    .expect("plan fits");

    let mut builder = IngotBuilder::new(Key::of(b"callee x86"));
    builder.symbol(0x5E17);
    builder.code(&[0xC3]);
    let callee = builder.finish().expect("callee ingot");
    let callee_binding = image.link(&callee).expect("callee links");

    let forged = emit_fixture(Target::LinuxX86_64);
    let binding = image.link(&forged).expect("the forged ingot links");

    let call_off = usize::try_from(forged.relocs()[0].code_off).expect("fits usize");
    let site_addr = binding.slot_addr + call_off as u64;
    assert_eq!(
        image.code_at(site_addr, 5).expect("in range"),
        x86_64::call(site_addr, callee_binding.slot_addr),
        "the link wrote the §2.5.3 CALL rel32 into the reserved span"
    );
}

#[test]
fn the_report_reports_the_pipeline_facts() {
    // The drive report carries the facts a §4.1-style budget table reads:
    // the register pressure, the emitted code length, the reloc count,
    // and the record key. The honest fixture is clean on both targets.
    for target in [
        Target::AppleSilicon,
        Target::LinuxArm64,
        Target::LinuxX86_64,
    ] {
        let report: ForgeReport = drive_forge(&forge_schedule(), target);
        assert_eq!(
            report.violations,
            Vec::new(),
            "{target:?} honest run is clean"
        );
        assert!(report.pressure <= REGISTERS);
        assert!(report.code_len > 0);
        assert_eq!(report.relocs, 1, "the fixture makes exactly one call");
    }
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_x86_forged_call_pair_executes_through_the_image() {
    // §2.4.3's interim encoder-level execution pin, and the regression
    // control for the two-operand IMUL: the -O0 pipeline emits a callee
    // (`const 17; ret`) and a caller (`call; const 2; mul; ret`), the §2.5.6
    // dev link patches the caller's `CALL rel32` span in place, and the
    // §2.5.4 GOT release store publishes both entries. Executing the pair
    // through the image must compute 17 * 2 — a wrong Mul encoding (the
    // destination register multiplied instead of the source operand)
    // returns garbage and is caught here, not on the target.
    const CALLEE: u64 = 0xAA;

    let mut body = Body::new(0);
    let zero = body.push(Inst::const_(0, 0));
    let other = body.push(Inst::const_(0, 0));
    let call_site = body.push(Inst::call(0, CALLEE, zero, other));
    let two = body.push(Inst::const_(0, 2));
    let product = body.push(Inst::mul(0, call_site, two));
    body.push(Inst::ret(0, product));

    let emitted_caller = emit(
        &body,
        &fixture_id(1),
        Tier::Dev,
        0xBB,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the caller emits");
    let mut callee_body = Body::new(0);
    let seventeen = callee_body.push(Inst::const_(0, 17));
    callee_body.push(Inst::ret(0, seventeen));
    let emitted_leaf = emit(
        &callee_body,
        &fixture_id(2),
        Tier::Dev,
        CALLEE,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the callee emits");

    let plan = ImagePlan {
        slots: 3 * 4096,
        rodata: 2 * 4096,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    };
    let mut image = smelt_cas::Image::dual_mapped(plan).expect("the dual map opens");
    // Callees link before callers: the caller's CALL span names a symbol
    // the image must have bound.
    image.link(&emitted_leaf).expect("the callee links");
    image.link(&emitted_caller).expect("the caller links");
    let handle = image.entry_handle(0xBB).expect("the caller published");
    assert_eq!(
        handle.call_x86_64(),
        34,
        "the forged call pair computes 17 * 2 (INV-03's bytes are the plan's)"
    );
    let callee_handle = image.entry_handle(CALLEE).expect("the callee published");
    assert_eq!(callee_handle.call_x86_64(), 17, "the callee computes 17");
}

/// The relocation spaces are disjoint (the W53 slice-2 fixture's own
/// refusal): a `DataPtr` record's `code_off` names a RODATA offset (the
/// patcher's site arithmetic runs on the binding's rodata base), every
/// other kind's names a CODE offset. A numeric tie across the two spaces
/// patches two different bytes, so the builder refuses only same-space
/// duplicates — and the tie itself is legal (the Location record's rodata
/// offset lands on a code offset whenever the fixture's file path is
/// short enough; the crate name must not decide the emit).
#[test]
fn a_dataptr_and_a_code_reloc_may_share_a_numeric_offset() {
    // Same-space duplicates stay refused: two code-space relocs at one
    // code offset would patch one site twice.
    let mut builder = IngotBuilder::new(Key::of(b"duplicate code site"));
    builder.symbol(0xA11CE);
    builder.code(&[0x90; 16]);
    builder.reloc(Reloc::new(8, RelocKind::RipRel, 0x51D));
    builder.reloc(Reloc::new(8, RelocKind::RipRel, 0x51E));
    let outcome = builder.finish();
    assert!(
        outcome.is_err(),
        "two code-space relocs at one code offset stay refused"
    );

    // The cross-space tie assembles: the DataPtr's 8 names rodata byte 8
    // while the code reloc's 8 names code byte 8.
    let mut builder = IngotBuilder::new(Key::of(b"cross-space tie"));
    builder.symbol(0xB0B);
    builder.code(&[0x90; 16]);
    builder.rodata(&[0x42; 16]);
    builder.reloc(Reloc::new(8, RelocKind::RipRel, 0x51D));
    builder.reloc(Reloc::new(8, RelocKind::DataPtr, 4));
    let ingot = builder
        .finish()
        .expect("a DataPtr and a code reloc at one numeric offset are different sites");
    let mut code_sites = 0;
    let mut rodata_sites = 0;
    for reloc in ingot.relocs() {
        if RelocKind::from_code(reloc.kind) == Some(RelocKind::DataPtr) {
            rodata_sites += 1;
        } else {
            code_sites += 1;
        }
    }
    assert_eq!(code_sites, 1, "the code-space reloc rides");
    assert_eq!(rodata_sites, 1, "the rodata-space reloc rides");
}
