//! W125 encoding pins (`docs/ARCHITECTURE.md` §5, control-flow joins):
//! `Op::Phi = 32` (the zero-byte SSA definition at a join) and
//! `Op::PhiMove = 33` (the predecessor-edge register move) round-trip
//! through their discriminants, verify, allocate, and encode on both the
//! x86-64 and `AArch64` targets.

use smelt_cas::{
    Body, CompileId, ForgeViolation, Inst, Op, Panic, Producer, Target, Tier, emit, regalloc,
    verify,
};

fn emit_code(body: &Body, target: Target, id: u8) -> Vec<u8> {
    emit(
        body,
        &CompileId::from_bytes([id; 32]),
        Tier::Dev,
        0x1250 + u64::from(id),
        target,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the join body emits")
    .code()
    .to_vec()
}

fn single_join_body() -> (Body, u32) {
    let mut body = Body::new(2);
    let phi = body.alloc_handle();
    body.insert_raw(0, Inst::phi(0).with_dst(phi));
    body.push(Inst::phi_move(0, phi, 0));
    body.push(Inst::ret(0, phi));
    (body, phi)
}

#[test]
fn the_phi_ops_round_trip_through_their_discriminants() {
    assert_eq!(Op::Phi.code(), 32);
    assert_eq!(Op::PhiMove.code(), 33);
    assert_eq!(Op::from_code(32), Some(Op::Phi));
    assert_eq!(Op::from_code(33), Some(Op::PhiMove));
    assert_eq!(Op::from_code(34), None);
    assert!(Op::Phi.defines_dst(), "the phi defines its join value");
    assert!(!Op::Phi.reads_a() && !Op::Phi.reads_b());
    assert!(!Op::PhiMove.defines_dst(), "the edge move defines nothing");
    assert!(
        Op::PhiMove.reads_a(),
        "the edge move reads its incoming value"
    );
    assert!(!Op::PhiMove.reads_b());
    assert!(!Op::Phi.is_terminator() && !Op::PhiMove.is_terminator());
}

#[test]
fn a_phi_move_naming_no_phi_refuses_verification() {
    let mut body = Body::new(1);
    body.push(Inst::phi_move(0, 7, 0));
    body.push(Inst::ret(0, 0));
    assert!(
        verify(&body).contains(&ForgeViolation::DanglingHandle),
        "a phi move must target a phi definition"
    );
}

#[test]
fn the_x86_64_phi_move_encodes_a_register_move() {
    let (body, _) = single_join_body();
    assert!(verify(&body).is_empty(), "the join body verifies");
    let alloc = regalloc(&body);
    assert!(alloc.violations.is_empty(), "the join body allocates");
    let code = emit_code(&body, Target::LinuxX86_64, 1);
    // Args: h0 -> rbx, h1 -> rbp; phi -> r8. The edge move is
    // mov r8, rbx = REX.W+B 89 ModRM(11, 011, 000) = 49 89 D8.
    assert!(
        code.windows(3).any(|window| window == [0x49, 0x89, 0xD8]),
        "the x86-64 phi move encodes mov r8, rbx: {code:02x?}"
    );
}

#[test]
fn the_aarch64_phi_move_encodes_a_mov_word() {
    let (body, _) = single_join_body();
    assert!(verify(&body).is_empty(), "the join body verifies");
    let code = emit_code(&body, Target::LinuxArm64, 2);
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    // Args: h0 -> x2, h1 -> x3; phi -> x4. The edge move is
    // mov x4, x2 = ORR x4, xzr, x2 = 0xAA0203E4.
    assert!(
        words.contains(&0xAA02_03E4),
        "the AArch64 phi move encodes mov x4, x2: {words:08x?}"
    );
}

#[test]
fn a_diamond_join_emits_on_both_targets() {
    let mut body = Body::new(2);
    let phi = body.alloc_handle();
    let cond = body.push(Inst::cmp_lt(0, 0, 1));
    body.push(Inst::bz(0, cond, 2));
    let one = body.push(Inst::const_(1, 1));
    let then = body.push(Inst::add(1, 0, one));
    body.push(Inst::phi_move(1, phi, then));
    body.push(Inst::br(1, 3));
    let one_else = body.push(Inst::const_(2, 1));
    let other = body.push(Inst::sub(2, 1, one_else));
    body.push(Inst::phi_move(2, phi, other));
    body.push(Inst::br(2, 3));
    let at = body.insts().len();
    body.insert_raw(at, Inst::phi(3).with_dst(phi));
    body.push(Inst::ret(3, phi));
    assert!(verify(&body).is_empty(), "the diamond verifies");
    let x86 = emit_code(&body, Target::LinuxX86_64, 3);
    let arm = emit_code(&body, Target::LinuxArm64, 4);
    assert!(!x86.is_empty() && !arm.is_empty());
    assert_eq!(arm.len() % 4, 0, "the AArch64 body is word-aligned");
}
