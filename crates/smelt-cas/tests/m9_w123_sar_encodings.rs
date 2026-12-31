//! W123 encoding pins (`docs/ARCHITECTURE.md` §5, D-04 subset v9 — the
//! integer-cast sub-order's arithmetic right shift):
//!
//! > "Op::Sar = 31 in smelt-cas/src/forge.rs (from_code/reads_a/reads_b/
//! >  defines_dst/is_impure/inst_bytes + BOTH encoders). x86-64 SAR r/m64,
//! >  CL; AArch64 ASRV. The arithmetic right shift is PURE — the -O2
//! >  is_pure and fold_consts tables grow it exactly like Shl/Shr."
//!
//! The x86-64 pin is the exact `sar dst, cl` bytes the allocator's
//! arg/result registers produce; the `AArch64` ASRV word is byte-pinned
//! here and also executed by the W123 acceptance on this arm64 host.

use smelt_cas::{Body, CompileId, Inst, Op, Panic, Producer, Target, Tier, cse, emit};

/// The SAR fixture: `dst = a >> b` (arithmetic) returning the shifted word.
fn sar_body() -> Body {
    let mut body = Body::new(2);
    let d = body.push(Inst::sar(0, 0, 1));
    body.push(Inst::ret(0, d));
    body
}

fn emit_words(target: Target, id: u8) -> Vec<u8> {
    let body = sar_body();
    emit(
        &body,
        &CompileId::from_bytes([id; 32]),
        Tier::Dev,
        0xAB_E0 + u64::from(id),
        target,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the sar body emits")
    .code()
    .to_vec()
}

#[test]
fn the_sar_op_round_trips_through_its_discriminant() {
    assert_eq!(Op::Sar.code(), 31);
    assert_eq!(Op::from_code(31), Some(Op::Sar));
    assert_eq!(Op::from_code(32), None);
    assert!(Op::Sar.reads_a(), "the SAR op reads a");
    assert!(Op::Sar.reads_b(), "the SAR op reads b");
    assert!(Op::Sar.defines_dst(), "the SAR op defines dst");
    assert!(!Op::Sar.is_impure(), "the SAR op is pure");
    assert!(!Op::Sar.is_terminator(), "the SAR op is no terminator");
}

#[test]
fn cse_merges_two_identical_sars() {
    let mut body = Body::new(2);
    let first = body.push(Inst::sar(0, 0, 1));
    let second = body.push(Inst::sar(0, 0, 1));
    let sum = body.push(Inst::add(0, first, second));
    body.push(Inst::ret(0, sum));
    let merged = cse(&mut body);
    assert_eq!(merged, 1, "the pure SAR merges");
    let remaining = body
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Sar))
        .count();
    assert_eq!(remaining, 1, "one SAR survives");
}

#[test]
fn the_x86_64_sar_encodes_sar_cl() {
    let code = emit_words(Target::LinuxX86_64, 1);
    // The allocator binds a -> rbx (arg 0), b -> rbp (arg 1), dst -> r8:
    // mov r8, rbx (4C 89 D8), mov rcx, rbp (48 89 E9), then
    // sar r8, cl (49 D3 F8).
    let pinned: [u8; 3] = [0x49, 0xD3, 0xF8];
    assert!(
        code.windows(3).any(|w| w == pinned),
        "the SAR r64, CL form rides the code: {code:02x?}"
    );
}

#[test]
fn the_aarch64_sar_encodes_the_asrv_word() {
    let code = emit_words(Target::LinuxArm64, 2);
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // ASRV Xd, Xn, Xm: base 0x9AC0_2800, Rm = x3 (arg 1), Rn = x2
    // (arg 0), Rd = x4 (dst).
    let expected = 0x9AC0_2800 | (3 << 16) | (2 << 5) | 4;
    assert!(
        words.contains(&expected),
        "the ASRV word rides the code: {words:08x?}"
    );
}
