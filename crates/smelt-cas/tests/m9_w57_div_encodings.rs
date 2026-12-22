//! W57 encoding pins (`docs/ARCHITECTURE.md` §5, Phase P12, D-04 subset
//! v5 — the Div/Rem sub-order):
//!
//! > "Op::Div=23/Op::Rem=24 in smelt-cas/src/forge.rs (from_code/
//! >  reads_a/reads_b/defines_dst/is_impure/inst_bytes + BOTH encoders).
//! >  x86-64 IDIV is FIXED-REGISTER: the dividend marshals into RAX, CQO
//! >  sign-extends into RDX:RAX, the divisor into RCX, IDIV, then the
//! >  quotient (RAX) or remainder (RDX) moves into dst. AArch64 SDIV +
//! >  MSUB byte-pinned, not-run on this x86 host. is_impure = true for
//! >  both."
//!
//! The pins hold the encoders to the bytes the LLVM toolchain assembles
//! for the same operations (`48 99` = CQO, `48 F7 F9` = `idiv rcx`,
//! `sdiv x4, x2, x3` = `0x9AC0_0C00` with the register fields, `msub` =
//! `0x9B00_8000`) — the `AArch64` words are byte-pinned here, the EXECUTION
//! on that ISA stays the standing not-run set (the W54/W56 convention:
//! never a stable simulation marked done).

use smelt_cas::{Body, CompileId, Inst, Op, Panic, Producer, Target, Tier, cse, emit};

/// The division fixture: `dst = op(a, b)` returning `dst` — the minimal
/// body that exercises the fixed-register marshaling and the result move.
fn div_body(op: Op) -> Body {
    let mut body = Body::new(2);
    let d = if op == Op::Div {
        body.push(Inst::div(0, 0, 1))
    } else {
        body.push(Inst::rem(0, 0, 1))
    };
    body.push(Inst::ret(0, d));
    body
}

#[test]
fn the_div_rem_ops_round_trip_through_their_discriminants() {
    assert_eq!(Op::Div.code(), 23);
    assert_eq!(Op::Rem.code(), 24);
    assert_eq!(Op::from_code(23), Some(Op::Div));
    assert_eq!(Op::from_code(24), Some(Op::Rem));
    // The division ops read both operands and define dst — and they are
    // IMPURE (the machine op traps on the zero divisor; the -O2 is_pure
    // table never grows them, the exact inversion of the W56 shift pin).
    for op in [Op::Div, Op::Rem] {
        assert!(op.reads_a(), "the division op reads a");
        assert!(op.reads_b(), "the division op reads b");
        assert!(op.defines_dst(), "the division op defines dst");
        assert!(op.is_impure(), "the division op is impure (the trap edge)");
    }
}

/// The `-O2` CSE pin: two identical `Div` instructions on the same
/// operands must NOT merge (the pass would fold two panic edges into
/// one); the same body's shape proves the `is_pure` table's discipline
/// behaviorally.
#[test]
fn cse_never_merges_two_identical_divs() {
    let mut body = Body::new(2);
    let first = body.push(Inst::div(0, 0, 1));
    let second = body.push(Inst::div(0, 0, 1));
    let sum = body.push(Inst::add(0, first, second));
    body.push(Inst::ret(0, sum));
    let merged = cse(&mut body);
    assert_eq!(merged, 0, "cse merges nothing in the div body");
    let divs = body
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Div))
        .count();
    assert_eq!(divs, 2, "both div edges survive (never merged)");
}

#[test]
fn the_x86_64_div_encodes_the_fixed_register_idiv() {
    let body = div_body(Op::Div);
    let ingot = emit(
        &body,
        &CompileId::from_bytes([11_u8; 32]),
        Tier::Dev,
        0xAB_CF,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the x86-64 div body emits");
    let code = ingot.code();
    // The allocator binds the two args to rbx/rbp (indices 0/1) and the
    // fresh dst to r8 (index 2): the sequence is mov rax, rbx (the
    // dividend) + mov rcx, rbp (the divisor) + CQO + idiv rcx + mov r8,
    // rax (the quotient) — the fourteen bytes the inst_bytes pre-pass
    // charges the division.
    let div: [u8; 14] = [
        0x48, 0x89, 0xD8, // mov rax, rbx
        0x48, 0x89, 0xE9, // mov rcx, rbp
        0x48, 0x99, // cqo
        0x48, 0xF7, 0xF9, // idiv rcx
        0x49, 0x89, 0xC0, // mov r8, rax
    ];
    assert!(
        code.windows(14).any(|w| w == div),
        "the fixed-register IDIV form rides the code: {code:02x?}"
    );
}

#[test]
fn the_x86_64_rem_moves_the_remainder_out_of_rdx() {
    let body = div_body(Op::Rem);
    let ingot = emit(
        &body,
        &CompileId::from_bytes([12_u8; 32]),
        Tier::Dev,
        0xAB_D0,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the x86-64 rem body emits");
    let code = ingot.code();
    // The remainder rides the same IDIV form, but the result move reads
    // RDX (register 2): 49 89 D0, never the quotient's 49 89 C0.
    let rem: [u8; 14] = [
        0x48, 0x89, 0xD8, // mov rax, rbx
        0x48, 0x89, 0xE9, // mov rcx, rbp
        0x48, 0x99, // cqo
        0x48, 0xF7, 0xF9, // idiv rcx
        0x49, 0x89, 0xD0, // mov r8, rdx
    ];
    assert!(
        code.windows(14).any(|w| w == rem),
        "the remainder move reads RDX: {code:02x?}"
    );
    let quotient_move: [u8; 3] = [0x49, 0x89, 0xC0];
    assert!(
        !code.windows(3).any(|w| w == quotient_move),
        "no quotient move leaked into the rem body: {code:02x?}"
    );
}

#[test]
fn the_aarch64_div_encodes_the_sdiv_word() {
    let body = div_body(Op::Div);
    let ingot = emit(
        &body,
        &CompileId::from_bytes([13_u8; 32]),
        Tier::Dev,
        0xAB_D1,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the AArch64 div body emits");
    let code = ingot.code();
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // SDIV Xd, Xn, Xm: the fixed base 0x9AC0_0C00 (the LLVM-pinned
    // signed-division word) with Xm = x3, Xn = x2, Xd = x4 (the
    // allocator's indices 1/0/2 + the mini-ABI's x2 offset).
    let expected = 0x9AC0_0C00 | (3 << 16) | (2 << 5) | 4;
    assert!(
        words.contains(&expected),
        "the SDIV word rides the code: {words:08x?}"
    );
}

#[test]
fn the_aarch64_rem_encodes_the_sdiv_msub_fold() {
    let body = div_body(Op::Rem);
    let ingot = emit(
        &body,
        &CompileId::from_bytes([14_u8; 32]),
        Tier::Dev,
        0xAB_D2,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the AArch64 rem body emits");
    let code = ingot.code();
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // The remainder is `a - (a / b) * b`: SDIV into the intra-procedure
    // scratch x17, then MSUB Xd, Xn, Xm, Xa (0x9B00_8000) computing
    // `x4 = x2 - x17 * x3` — Rm = x3 (bits 16), Ra = x2 (bits 10),
    // Rn = x17 (bits 5), Rd = x4.
    let sdiv = 0x9AC0_0C00 | (3 << 16) | (2 << 5) | 0x11;
    let msub = 0x9B00_8000 | (3 << 16) | (2 << 10) | (0x11 << 5) | 4;
    assert!(
        words.contains(&sdiv) && words.contains(&msub),
        "the SDIV+MSUB fold rides the code: {words:08x?}"
    );
    // The fold's two words sit adjacent (SDIV, then its MSUB consumer) —
    // the pair the prologue's arg moves and the ret's move+RET surround.
    let pair_at = words
        .windows(2)
        .position(|pair| pair[0] == sdiv && pair[1] == msub);
    assert!(pair_at.is_some(), "the SDIV+MSUB words are adjacent");
}
