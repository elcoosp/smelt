//! W65 encoding pins (`docs/ARCHITECTURE.md` §5, D-04 subset v7 — the
//! comparison set):
//!
//! > "Op::CmpEq=25/CmpNe=26/CmpLe=27/CmpGt=28/CmpGe=29 in
//! >  smelt-cas/src/forge.rs (from_code/reads_a/reads_b/defines_dst/
//! >  is_impure/inst_bytes + BOTH encoders). x86-64 CMP + SETcc (the
//! >  zeroed destination + CMP r/m64, r64 + SETE/SETNE/SETLE/SETG/SETGE);
//! >  AArch64 SUBS + CSET byte-pinned. The comparison set is PURE — the
//! >  -O2 is_pure table grows it exactly like CmpLt."
//!
//! Every comparison returns the 0/1 word (`dst` zeroed before the compare,
//! then the condition folded into its low byte; the `AArch64` CSET writes
//! the whole word). The x86-64 pin is the exact fourteen bytes the
//! allocator's arg/result registers (rbx, rbp, r8) produce; the `AArch64`
//! words are byte-pinned here, and the arm lane's execution rides the
//! host's own acceptance on the Apple Silicon lane.

use smelt_cas::{Body, CompileId, Inst, Op, Panic, Producer, Target, Tier, cse, emit};

/// The comparison fixture: `dst = cmp(a, b)` returning the 0/1 word.
fn cmp_body(op: Op) -> Body {
    let mut body = Body::new(2);
    let d = body.push(match op {
        Op::CmpLt => Inst::cmp_lt(0, 0, 1),
        Op::CmpEq => Inst::cmp_eq(0, 0, 1),
        Op::CmpNe => Inst::cmp_ne(0, 0, 1),
        Op::CmpLe => Inst::cmp_le(0, 0, 1),
        Op::CmpGt => Inst::cmp_gt(0, 0, 1),
        Op::CmpGe => Inst::cmp_ge(0, 0, 1),
        _ => panic!("not a comparison op"),
    });
    body.push(Inst::ret(0, d));
    body
}

fn emit_words(op: Op, target: Target, id: u8) -> Vec<u8> {
    let body = cmp_body(op);
    emit(
        &body,
        &CompileId::from_bytes([id; 32]),
        Tier::Dev,
        0xAB_D0 + u64::from(id),
        target,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the comparison body emits")
    .code()
    .to_vec()
}

#[test]
fn the_comparison_ops_round_trip_through_their_discriminants() {
    for (op, code) in [
        (Op::CmpEq, 25),
        (Op::CmpNe, 26),
        (Op::CmpLe, 27),
        (Op::CmpGt, 28),
        (Op::CmpGe, 29),
    ] {
        assert_eq!(op.code(), code);
        assert_eq!(Op::from_code(code), Some(op));
        assert!(op.reads_a(), "the comparison op reads a");
        assert!(op.reads_b(), "the comparison op reads b");
        assert!(op.defines_dst(), "the comparison op defines dst");
        assert!(!op.is_impure(), "the comparison op is pure");
        assert!(!op.is_terminator(), "the comparison op is no terminator");
    }
}

#[test]
fn cse_merges_two_identical_comparisons() {
    for op in [Op::CmpEq, Op::CmpNe, Op::CmpLe, Op::CmpGt, Op::CmpGe] {
        let mut body = Body::new(2);
        let first = body.push(match op {
            Op::CmpEq => Inst::cmp_eq(0, 0, 1),
            Op::CmpNe => Inst::cmp_ne(0, 0, 1),
            Op::CmpLe => Inst::cmp_le(0, 0, 1),
            Op::CmpGt => Inst::cmp_gt(0, 0, 1),
            _ => Inst::cmp_ge(0, 0, 1),
        });
        let second = body.push(match op {
            Op::CmpEq => Inst::cmp_eq(0, 0, 1),
            Op::CmpNe => Inst::cmp_ne(0, 0, 1),
            Op::CmpLe => Inst::cmp_le(0, 0, 1),
            Op::CmpGt => Inst::cmp_gt(0, 0, 1),
            _ => Inst::cmp_ge(0, 0, 1),
        });
        let sum = body.push(Inst::add(0, first, second));
        body.push(Inst::ret(0, sum));
        let merged = cse(&mut body);
        assert_eq!(merged, 1, "the pure comparison merges ({op:?})");
        let remaining = body
            .insts()
            .iter()
            .filter(|inst| inst.op_enum() == Some(op))
            .count();
        assert_eq!(remaining, 1, "one comparison survives ({op:?})");
    }
}

#[test]
fn the_x86_64_comparisons_encode_zero_cmp_setcc() {
    // The allocator binds the args to rbx/rbp and the fresh dst to r8:
    // zero r8 (49 C7 C0 00..), CMP rbx, rbp (48 39 EB), SETcc r8b
    // (49 0F <cc> C0).
    let setcc = [
        (Op::CmpLt, 0x9C_u8),
        (Op::CmpEq, 0x94),
        (Op::CmpNe, 0x95),
        (Op::CmpLe, 0x9E),
        (Op::CmpGt, 0x9F),
        (Op::CmpGe, 0x9D),
    ];
    for (index, (op, cc)) in setcc.into_iter().enumerate() {
        let code = emit_words(
            op,
            Target::LinuxX86_64,
            u8::try_from(index + 1).unwrap_or(1),
        );
        let pinned: [u8; 14] = [
            0x49, 0xC7, 0xC0, 0x00, 0x00, 0x00, 0x00, // mov r8, 0
            0x48, 0x39, 0xEB, // cmp rbx, rbp
            0x49, 0x0F, cc, 0xC0, // setcc r8b
        ];
        assert!(
            code.windows(14).any(|w| w == pinned),
            "the {op:?} zero+CMP+SETcc form rides the code: {code:02x?}"
        );
    }
}

#[test]
fn the_aarch64_comparisons_encode_subs_cset() {
    // The args arrive in x2/x3 and the fresh dst lands in x4: SUBS XZR,
    // x2, x3 then CSINC x4, xzr, xzr, <inverted condition> (the CSET
    // form). LT = GE (0xA), EQ = NE (0x1), NE = EQ (0x0), LE = GT (0xC),
    // GT = LE (0xD), GE = LT (0xB).
    let inverted = [
        (Op::CmpLt, 0xA_u32),
        (Op::CmpEq, 0x1),
        (Op::CmpNe, 0x0),
        (Op::CmpLe, 0xC),
        (Op::CmpGt, 0xD),
        (Op::CmpGe, 0xB),
    ];
    for (index, (op, inv)) in inverted.into_iter().enumerate() {
        let code = emit_words(
            op,
            Target::LinuxArm64,
            u8::try_from(index + 10).unwrap_or(10),
        );
        let words: Vec<u32> = code
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| u32::from_le_bytes(*w))
            .collect();
        let subs = 0xEB00_0000 | (3 << 16) | (2 << 5) | 31;
        let cset = 0x9A80_0000 | (31 << 16) | (inv << 12) | (1 << 10) | (31 << 5) | 4;
        assert!(
            words.windows(2).any(|pair| pair == [subs, cset]),
            "the {op:?} SUBS+CSET pair rides the code: {words:08x?}"
        );
    }
}
