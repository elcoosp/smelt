//! W81 encoding pins (`docs/ARCHITECTURE.md` §5, D-04 subset v8 — the
//! bitwise NOT sub-order):
//!
//! > "Op::Not = 30 in smelt-cas/src/forge.rs (from_code/reads_a/reads_b/
//! >  defines_dst/is_impure/inst_bytes + BOTH encoders). x86-64 MOV +
//! >  NOT; AArch64 MVN byte-pinned, not-run on this x86-64 host. The
//! >  bitwise NOT is PURE — the -O2 is_pure table grows it exactly like
//! >  the W54 bitwise trio."
//!
//! The x86-64 pin is the exact six bytes (`mov dst, a; not dst`) the
//! allocator's arg/result registers (rbx, rbp) produce; the `AArch64`
//! word (`mvn x3, x2` = `0xAA22_03E3`) is byte-pinned here, and its
//! execution stays the standing not-run set on this x86-64 host (the
//! W54/W56/W57 lane convention).

use smelt_cas::{Body, CompileId, Inst, Op, Panic, Producer, Target, Tier, cse, emit};

/// The NOT fixture: `dst = !a` returning the inverted word.
fn not_body() -> Body {
    let mut body = Body::new(1);
    let d = body.push(Inst::not(0, 0));
    body.push(Inst::ret(0, d));
    body
}

fn emit_words(target: Target, id: u8) -> Vec<u8> {
    let body = not_body();
    emit(
        &body,
        &CompileId::from_bytes([id; 32]),
        Tier::Dev,
        0xAB_E0 + u64::from(id),
        target,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the not body emits")
    .code()
    .to_vec()
}

#[test]
fn the_not_op_round_trips_through_its_discriminant() {
    assert_eq!(Op::Not.code(), 30);
    assert_eq!(Op::from_code(30), Some(Op::Not));
    assert_eq!(Op::from_code(31), Some(Op::Sar));
    assert_eq!(Op::from_code(32), None);
    assert!(Op::Not.reads_a(), "the NOT op reads a");
    assert!(!Op::Not.reads_b(), "the NOT op reads no b");
    assert!(Op::Not.defines_dst(), "the NOT op defines dst");
    assert!(!Op::Not.is_impure(), "the NOT op is pure");
    assert!(!Op::Not.is_terminator(), "the NOT op is no terminator");
}

#[test]
fn cse_merges_two_identical_nots() {
    let mut body = Body::new(1);
    let first = body.push(Inst::not(0, 0));
    let second = body.push(Inst::not(0, 0));
    let sum = body.push(Inst::add(0, first, second));
    body.push(Inst::ret(0, sum));
    let merged = cse(&mut body);
    assert_eq!(merged, 1, "the pure NOT merges");
    let remaining = body
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Not))
        .count();
    assert_eq!(remaining, 1, "one NOT survives");
}

#[test]
fn the_x86_64_not_encodes_mov_not() {
    let code = emit_words(Target::LinuxX86_64, 1);
    // The allocator binds the arg to rbx and the fresh dst to rbp:
    // mov rbp, rbx (48 89 DD), then NOT rbp (48 F7 D5) — six bytes.
    let pinned: [u8; 6] = [0x48, 0x89, 0xDD, 0x48, 0xF7, 0xD5];
    assert!(
        code.windows(6).any(|w| w == pinned),
        "the MOV+NOT form rides the code: {code:02x?}"
    );
}

#[test]
fn the_aarch64_not_encodes_the_mvn_word() {
    let code = emit_words(Target::LinuxArm64, 2);
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // MVN Xd, Xm = ORN Xd, XZR, Xm: base 0xAA20_0000, Rm = x2, Rn = xzr
    // (31), Rd = x3 — `mvn x3, x2` = 0xAA22_03E3.
    let expected = 0xAA20_0000 | (2 << 16) | (31 << 5) | 3;
    assert!(
        words.contains(&expected),
        "the MVN word rides the code: {words:08x?}"
    );
}
