//! W88 acceptance: constant folding for the W65/W81 unary/binary ops.
//!
//! `fold_consts` folds an instruction whose operands are all known
//! [`Op::Const`] immediates into the constant result: the pure signed
//! comparisons, [`Op::Not`], and the pure word bitwise/shift ops. The
//! expected values are Rust's own arithmetic; a shift amount at or above
//! the 64-bit word width is not well defined and must be refused.

use smelt_cas::{
    Body, Inst, Op, Pass, PassViolation, drive_pipeline, fold_consts, pipeline_schedule,
    planted_skipped_pass, planted_wrong_order, verify,
};

fn op_inst(op: Op, a: u32, b: u32) -> Inst {
    match op {
        Op::Not => Inst::not(0, a),
        Op::CmpLt => Inst::cmp_lt(0, a, b),
        Op::CmpEq => Inst::cmp_eq(0, a, b),
        Op::CmpNe => Inst::cmp_ne(0, a, b),
        Op::CmpLe => Inst::cmp_le(0, a, b),
        Op::CmpGt => Inst::cmp_gt(0, a, b),
        Op::CmpGe => Inst::cmp_ge(0, a, b),
        Op::Xor => Inst::xor(0, a, b),
        Op::And => Inst::and(0, a, b),
        Op::Or => Inst::or(0, a, b),
        Op::Shl => Inst::shl(0, a, b),
        Op::Shr => Inst::shr(0, a, b),
        other => panic!("unexpected op in fold fixture: {other:?}"),
    }
}

fn fixture(op: Op, a: u64, b: u64) -> (Body, u32) {
    let mut body = Body::new(0);
    let ca = body.push(Inst::const_(0, a));
    let cb = body.push(Inst::const_(0, b));
    let dst = body.push(op_inst(op, ca, cb));
    body.push(Inst::ret(0, dst));
    (body, dst)
}

fn folded_imm(body: &Body, dst: u32) -> Option<u64> {
    body.insts()
        .iter()
        .find(|inst| inst.dst == dst && inst.op_enum() == Some(Op::Const))
        .map(|inst| inst.imm)
}

#[test]
fn the_pure_comparisons_fold_to_rust_results() {
    let cases = [
        (Op::CmpLt, 3, 5),
        (Op::CmpLt, 5, 3),
        (Op::CmpLt, (-1_i64).cast_unsigned(), 1),
        (Op::CmpEq, 7, 7),
        (Op::CmpEq, 7, 8),
        (Op::CmpNe, 7, 8),
        (Op::CmpNe, 7, 7),
        (Op::CmpLe, 5, 5),
        (Op::CmpLe, 6, 5),
        (
            Op::CmpLe,
            (-9_i64).cast_unsigned(),
            (-2_i64).cast_unsigned(),
        ),
        (Op::CmpGt, 6, 5),
        (Op::CmpGt, 5, 5),
        (Op::CmpGe, 5, 5),
        (Op::CmpGe, 4, 5),
        (Op::CmpGe, (-1_i64).cast_unsigned(), 0),
    ];
    for (op, a, b) in cases {
        let (mut body, dst) = fixture(op, a, b);
        let folded = fold_consts(&mut body);
        let expected = match op {
            Op::CmpLt => u64::from(a.cast_signed() < b.cast_signed()),
            Op::CmpEq => u64::from(a == b),
            Op::CmpNe => u64::from(a != b),
            Op::CmpLe => u64::from(a.cast_signed() <= b.cast_signed()),
            Op::CmpGt => u64::from(a.cast_signed() > b.cast_signed()),
            Op::CmpGe => u64::from(a.cast_signed() >= b.cast_signed()),
            other => panic!("unexpected comparison: {other:?}"),
        };
        assert_eq!(folded, 1, "{op:?}({a}, {b}) folds exactly once");
        assert_eq!(
            folded_imm(&body, dst),
            Some(expected),
            "{op:?}({a}, {b}) folds to Rust's {expected}"
        );
        assert_eq!(verify(&body), Vec::new(), "the fold keeps SSA");
    }
}

#[test]
fn not_and_the_bitwise_shift_ops_fold_to_rust_results() {
    let cases = [
        (Op::Not, 0, 0),
        (Op::Not, 0x0F0F, 0),
        (Op::Not, u64::MAX, 0),
        (Op::Xor, 0xF0F0, 0xFF00),
        (Op::And, 0xF0F0, 0xFF00),
        (Op::Or, 0xF0F0, 0xFF00),
        (Op::Shl, 1, 0),
        (Op::Shl, 3, 5),
        (Op::Shl, 1, 63),
        (Op::Shr, 1 << 63, 63),
        (Op::Shr, 0xF0F0, 8),
        (Op::Shr, 0xF0F0, 0),
    ];
    for (op, a, b) in cases {
        let (mut body, dst) = fixture(op, a, b);
        let folded = fold_consts(&mut body);
        let expected = match op {
            Op::Not => !a,
            Op::Xor => a ^ b,
            Op::And => a & b,
            Op::Or => a | b,
            Op::Shl => a << b,
            Op::Shr => a >> b,
            other => panic!("unexpected bitwise op: {other:?}"),
        };
        assert_eq!(folded, 1, "{op:?}({a}, {b}) folds exactly once");
        assert_eq!(
            folded_imm(&body, dst),
            Some(expected),
            "{op:?}({a}, {b}) folds to Rust's {expected}"
        );
        assert_eq!(verify(&body), Vec::new(), "the fold keeps SSA");
    }
}

#[test]
fn a_shift_by_the_word_width_is_refused() {
    for op in [Op::Shl, Op::Shr] {
        for amount in [64_u64, 65, u64::MAX] {
            let (mut body, dst) = fixture(op, 0x1234, amount);
            let folded = fold_consts(&mut body);
            assert_eq!(
                folded, 0,
                "{op:?} by {amount} is not well defined: refuse to fold"
            );
            let inst = body
                .insts()
                .iter()
                .find(|inst| inst.dst == dst)
                .expect("the shift instruction survives");
            assert_eq!(inst.op_enum(), Some(op), "the shift op stays, not a Const");
            assert_eq!(verify(&body), Vec::new(), "the refused shift keeps SSA");
        }
    }
}

#[test]
fn fold_consts_is_idempotent_and_chains_to_a_fixed_point() {
    // c0 = 2, c1 = 5; lt = c0 < c1 (1); inv = !lt (0); out = inv ^ c1 (5).
    let mut body = Body::new(0);
    let c0 = body.push(Inst::const_(0, 2));
    let c1 = body.push(Inst::const_(0, 5));
    let lt = body.push(Inst::cmp_lt(0, c0, c1));
    let inv = body.push(Inst::not(0, lt));
    let out = body.push(Inst::xor(0, inv, c1));
    body.push(Inst::ret(0, out));

    assert_eq!(fold_consts(&mut body), 3, "the whole chain folds");
    assert_eq!(verify(&body), Vec::new(), "the fixed point keeps SSA");
    assert_eq!(folded_imm(&body, lt), Some(1));
    assert_eq!(folded_imm(&body, inv), Some(!1));
    assert_eq!(folded_imm(&body, out), Some(!1 ^ 5));
    assert!(
        body.insts()
            .iter()
            .all(|inst| matches!(inst.op_enum(), Some(Op::Const | Op::Ret | Op::Nop))),
        "no foldable op survives"
    );

    let before = body.clone();
    assert_eq!(fold_consts(&mut body), 0, "a second run folds nothing");
    assert_eq!(body, before, "the idempotent run leaves the body untouched");
}

#[test]
fn the_pipeline_applies_fold_consts_and_the_controls_still_fire() {
    // A foldable comparison rides the driven pipeline and becomes a Const.
    let mut body = Body::new(0);
    let c3 = body.push(Inst::const_(0, 3));
    let c5 = body.push(Inst::const_(0, 5));
    let lt = body.push(Inst::cmp_lt(0, c3, c5));
    body.push(Inst::ret(0, lt));
    let callees = std::collections::BTreeMap::new();
    let report = drive_pipeline(&body, &callees);
    assert_eq!(
        report.violations,
        Vec::new(),
        "the honest pipeline is clean"
    );
    assert_eq!(
        report
            .applied
            .iter()
            .map(|(pass, _)| *pass)
            .collect::<Vec<_>>(),
        Pass::ORDER.to_vec()
    );
    assert_eq!(
        report
            .applied
            .iter()
            .find(|(pass, _)| *pass == Pass::FoldConsts),
        Some(&(Pass::FoldConsts, 1)),
        "the pipeline folds the fixture's comparison: {:?}",
        report.applied
    );

    // The shared schedule still runs clean under the full pass order.
    let (schedule, schedule_callees) = pipeline_schedule();
    let honest = drive_pipeline(&schedule, &schedule_callees);
    assert_eq!(honest.violations, Vec::new());

    assert_eq!(
        planted_wrong_order().violations,
        vec![PassViolation::WrongOrder],
        "a reordered pipeline still trips the wrong-order control"
    );
    assert_eq!(
        planted_skipped_pass().violations,
        vec![PassViolation::UnappliedPass],
        "a truncated pipeline still trips the skipped-pass control"
    );
}
