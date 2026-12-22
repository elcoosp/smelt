//! W56 encoding pins (`docs/ARCHITECTURE.md` §5, Phase P12, D-04 v4 —
//! the shifts sub-order):
//!
//! > "Op::Shl + Op::Shr in smelt-cas/src/forge.rs (from_code/reads_a/
//! >  reads_b/defines_dst/is_impure/inst_bytes + BOTH encoders; x86
//! >  SHL/SHR are two-operand like Add/Sub/Xor; AArch64 LSL/LSR
//! >  feature-gated not-run on this host)."
//!
//! The pins hold the encoders to the words the LLVM toolchain assembles
//! for the same operations (`lsl x0, x0, x1` = 0x9AC12000, `lsr x0, x0,
//! x1` = 0x9AC12400; `48 D3 E0` = `shl r/m64, CL`) — the `AArch64` words
//! are byte-pinned here, the EXECUTION on that ISA stays the standing
//! not-run set (the W54/W18 convention: never a stable simulation marked
//! done).

use smelt_cas::{Body, CompileId, Inst, Op, Panic, Producer, Target, Tier, emit};

/// The shift fixture: `dst = op(a, b)` returning `dst` — the minimal body
/// that exercises the fresh-dst move, the count move, and the shift.
fn shift_body(op: Op) -> Body {
    let mut body = Body::new(2);
    let d = if op == Op::Shl {
        body.push(Inst::shl(0, 0, 1))
    } else {
        body.push(Inst::shr(0, 0, 1))
    };
    body.push(Inst::ret(0, d));
    body
}

#[test]
fn the_shift_ops_round_trip_through_their_discriminants() {
    assert_eq!(Op::Shl.code(), 19);
    assert_eq!(Op::Shr.code(), 20);
    assert_eq!(Op::from_code(19), Some(Op::Shl));
    assert_eq!(Op::from_code(20), Some(Op::Shr));
    // The shift ops read both operands, define dst, and stay pure — the
    // -O2 is_pure table's growth rides this classification.
    for op in [Op::Shl, Op::Shr] {
        assert!(op.reads_a(), "the shift op reads a");
        assert!(op.reads_b(), "the shift op reads b");
        assert!(op.defines_dst(), "the shift op defines dst");
        assert!(!op.is_impure(), "the shift op is pure (no flag, no memory)");
    }
}

#[test]
fn the_x86_64_shift_encodes_the_cl_form() {
    let body = shift_body(Op::Shl);
    let ingot = emit(
        &body,
        &CompileId::from_bytes([7_u8; 32]),
        Tier::Dev,
        0xAB_CD,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the x86-64 shift body emits");
    let code = ingot.code();
    // The allocator binds the two args to rbx/rbp (indices 0/1) and the
    // fresh dst to r8 (index 2): the shift sequence is mov r8, rbx (the
    // fresh-dst move) + mov rcx, rbp (the count into CL) + shl r8, cl —
    // the nine bytes the inst_bytes pre-pass charges the shift.
    let shl: [u8; 9] = [0x49, 0x89, 0xD8, 0x48, 0x89, 0xE9, 0x49, 0xD3, 0xE0];
    assert!(
        code.windows(9).any(|w| w == shl),
        "the SHL-by-CL form rides the code: {code:02x?}"
    );
    assert!(
        !code.windows(2).any(|w| w == [0xD3, 0xE8]),
        "no SHR reg field leaked into the shl body"
    );
}

#[test]
fn the_aarch64_shift_encodes_the_variable_shift_words() {
    let body = shift_body(Op::Shr);
    let ingot = emit(
        &body,
        &CompileId::from_bytes([9_u8; 32]),
        Tier::Dev,
        0xAB_CE,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the AArch64 shift body emits");
    let code = ingot.code();
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // LSRV Xd, Xn, Xm: the fixed base 0x9AC0_2400 (the LLVM-pinned `lsr
    // x0, x0, x1` = 0x9AC12400 names the same fixed bits) with Xm = x3,
    // Xn = x2, Xd = x4 (the allocator's indices 1/0/2 + the mini-ABI's
    // x2 offset).
    let expected = 0x9AC0_2400 | (3 << 16) | (2 << 5) | 4;
    assert!(
        words.contains(&expected),
        "the LSRV word rides the code: {words:08x?}"
    );
    // The LSLV opcode field never leaks into the shr body (the two
    // opcodes differ exactly in bit 10).
    let lslv = 0x9AC0_2000 | (3 << 16) | (2 << 5) | 4;
    assert!(
        !words.contains(&lslv),
        "no LSLV word leaked into the shr body: {words:08x?}"
    );
}
