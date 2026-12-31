//! The Forge SSA IR and the `-O0` emit pipeline — `smelt-codegen`'s stable seam.
//!
//! §2.4.3 "Forge SSA emitter, two opt levels" of `docs/ARCHITECTURE.md`:
//!
//! > "-O0 (dev): MIR → Forge SSA IR (32-byte insts, u32 handles) → isel →
//! >  regalloc → direct encoding. ~30–50 µs/function. No assembler, no
//! >  textual round-trip."
//!
//! §4.2's M2 deliverable names the emitter outright: "`smelt-codegen`
//! (content-key, Forge `-O0`)". [`compile_key`] ships the compile identity
//! that keys the emitted record; this module ships the emitter that produces
//! it. Producing the normalized MIR body from live rustc is the nightly
//! `rustc_middle` work of the backend (the same deferral [`testsel.rs`]
//! documents for `CodeId`); everything from that body onward is here and runs
//! on stable Rust: the 32-byte [`Inst`] record with `u32` value handles, the
//! SSA verifier ([`verify`]), the linear-scan register allocator over
//! last-use live ranges ([`regalloc`]), and [`emit`], which writes machine
//! encodings straight into an [`Ingot`] — no assembler, no textual
//! round-trip, and a second run emits byte-identical bytes (§3.6 invariant
//! 3). Cross-function calls reserve the §2.5.3 GOT-trampoline span and carry
//! an `AdrpLdrGot` (`AArch64`) or `RipRel` (x86-64) relocation naming the
//! callee symbol, so the §2.5 image links a forged ingot without any
//! emitter-side knowledge of placement ([`Image::link`] writes the §2.5.3
//! trampoline at the reserved span).
//!
//! Design decisions where the plan names a mechanism but not a rule:
//!
//! * **The ISA subset is minimal and asserted.** §2.5.3 pins the relocation
//!   encoders ("assert these base words in tests"); it does not pin the
//!   arithmetic subset. The `-O0` isel selects one fixed encoding per SSA op
//!   (`MOVZ`/`MOVK` materialization, shifted-register `ADD`/`SUB`, `MUL`,
//!   `SUBS`+`CSET` compare, `LDR`/`STR`, `SUBS`+`B.LT`+`BRK` bounds check,
//!   `CBZ`/`B`/`RET` control flow; x86-64 `MOV`/`ADD`/`SUB`/`IMUL`/`CMP`/
//!   `SETL`/`TEST`+`JE`/`JMP`/`UD2`/`CALL`/`RET`), and the acceptance tests
//!   assert every base word, so a wrong encoding fails in `tests/m2_forge.rs`
//!   rather than on the target.
//! * **Registers.** Eight values are allocatable (`AArch64` x2–x9, x86-64
//!   rbx/rbp/r8–r13); incoming args arrive in x0/x1 or rdi/rsi and move out
//!   in a two-move prologue, and call machinery clobbers x0/x1/x16 or
//!   rax/rcx/rdx — none of those are ever allocated. Pressure beyond eight
//!   is [`ForgeViolation::RegisterPressure`]; spilling is the nightly
//!   backend's register allocator, not this seam.
//! * **Calls.** A call site reserves the §2.5.3 trampoline span (12 B
//!   `AArch64`) or the `CALL rel32` span (5 B x86-64) as nops plus one
//!   relocation naming the callee symbol; the §2.5 image writes the real
//!   encoding at link. The plan's "args in x0/x1, result in x0" convention
//!   (§2.5.3 trampoline target register) is this seam's mini-ABI, documented
//!   here because no plan section names one.
//! * **Branches are position-independent.** Intra-body `Br`/`Bz` carry their
//!   offset in the instruction word itself (§2.5.3 relocations address
//!   cross-image patching, not intra-image control flow), so the emitted
//!   bytes are pure functions of the body — the determinism invariant.
//!
//! The oracle ([`drive_forge`]) holds the pipeline to §3.6 invariant 3
//! (determinism) and §3.7's planted-bug discipline: the SSA verifier catches
//! a read-before-def, a double assign, and a dangling handle
//! ([`planted_read_before_def`], [`planted_double_assign`],
//! [`planted_dangling_handle`]), and the register allocator's liveness check
//! catches an allocator that ignores live ranges
//! ([`planted_register_overwrite`]).
//!
//! [`compile_key`]: crate::compile_key
//! [`testsel.rs`]: crate::CodeId
//! [`Image::link`]: crate::Image::link

use std::collections::{BTreeMap, BTreeSet};

use bytemuck::{Pod, Zeroable};

use crate::content_key::CompileId;
use crate::content_key::{Panic, Producer, Target, Tier, compile_key, ingot_record_key};
use crate::error::Error;
use crate::format::Key;
use crate::ingot::{Ingot, IngotBuilder, Reloc, RelocKind};

/// The byte length of one Forge SSA instruction. §2.4.3: "(32-byte insts,
/// u32 handles)".
pub const INST_BYTES: usize = 32;

/// The number of allocatable registers. §2.4.3 names regalloc as a stage but
/// no register count; the seam allocates eight values (`AArch64` x2–x9,
/// x86-64 rbx/rbp/r8–r13).
pub const REGISTERS: usize = 8;

/// The maximum incoming-argument count: args arrive in x0/x1 (or rdi/rsi),
/// the two call-argument registers this seam's mini-ABI reserves.
pub const MAX_ARGS: usize = 2;

/// The fixture callee symbol the §2.5.3 relocation targets.
pub const CALLED_SYMBOL: u64 = 0x5E17;

/// The crate-qualified def path of the stock panic body the W53 overflow
/// edges call: `core::panicking::panic` (the `&str` + `&Location` form
/// the panic-const bodies forward to). The emitter's reloc, the image's
/// foreign binding, and the executor's address derivation all fold this
/// one path — the seam's symbol is a constant of the plan, never a
/// per-crate derivation.
pub const PANIC_EXTERN_PATH: &str = "core::panicking::panic";

/// The stable symbol id of [`PANIC_EXTERN_PATH`] — the first eight bytes
/// of the domain-separated BLAKE3 over the path, the same fold
/// `smelt_codegen::forge::symbol_of` applies to a foreign def's
/// crate-qualified path. The executor binds the stock body's address
/// under this symbol; the covered call relocs resolve through it.
///
/// # Panics
///
/// Panics when the fold's 32-byte key cannot be chunked into 8 bytes —
/// an invariant break, never a runtime input.
#[must_use]
pub fn panic_extern_symbol() -> u64 {
    let folded = Key::domain(SYMBOL_LABEL, &[PANIC_EXTERN_PATH.as_bytes()]);
    let raw: [u8; 8] = folded
        .as_bytes()
        .first_chunk::<8>()
        .expect("a 32-byte key has an 8-byte prefix")
        .to_owned();
    u64::from_le_bytes(raw)
}

/// The symbol-label domain the plan's symbol folds share (the codegen
/// crate's `SYMBOL_LABEL` carries the same literal).
pub const SYMBOL_LABEL: &str = "smelt symbol 1";

/// The dst sentinel: an instruction that produces no value.
pub const NO_VALUE: u32 = u32::MAX;

/// A Forge SSA opcode. §2.4.3: "MIR → Forge SSA IR (32-byte insts, u32
/// handles)". The set covers the ops the `-O0` isel selects for: pure
/// arithmetic, memory through a pointer, a bounds-style guard, a GOT call,
/// and intra-body control flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Op {
    /// Nothing; the `-O2` passes ([`crate::passes`]) replace dead
    /// instructions with it.
    Nop = 0,
    /// `dst = imm` — a 64-bit constant.
    Const = 1,
    /// `dst = a + b`.
    Add = 2,
    /// `dst = a - b`.
    Sub = 3,
    /// `dst = a * b`.
    Mul = 4,
    /// `dst = (a < b) as u64`.
    CmpLt = 5,
    /// `dst = memory[a]` — a load through a pointer value.
    Load = 6,
    /// `memory[a] = b` — a store through a pointer value; no dst.
    Store = 7,
    /// Trap unless `a < b` — the bounds-style guard; no dst.
    Check = 8,
    /// `dst = call symbol(a, b)` — a GOT-indirect call (§2.5.1 invariant 1).
    Call = 9,
    /// Jump to block `imm`; no dst, terminator.
    Br = 10,
    /// Jump to block `imm` when `a == 0`, else fall through; no dst,
    /// terminator.
    Bz = 11,
    /// `dst = a ^ b` — the W51 D-04 v2 sub-order's pure word XOR (the
    /// corpus leaf's `^` bodies carry it; no overflow edge exists).
    Xor = 13,
    /// `dst = the signed-overflow flag (0|1) of a + b` — the W51 D-04 v2
    /// sub-order's checked-add flag. The wrapping value rides [`Op::Add`]
    /// (the same machine word), the flag rides the machine's overflow
    /// condition; together they are the MIR `AddWithOverflow` tuple.
    AddOv = 14,
    /// `dst = the signed-overflow flag (0|1) of a - b` — the checked-sub
    /// flag beside [`Op::Sub`].
    SubOv = 15,
    /// `dst = the signed-overflow flag (0|1) of a * b` — the checked-mul
    /// flag beside [`Op::Mul`] (the full 128-bit product must sign-extend
    /// the low word for the flag to clear).
    MulOv = 16,
    /// Return `a`; no dst, terminator.
    Ret = 12,
    /// `dst = &rodata[imm]` — a pointer to the body's rodata at byte
    /// offset `imm`. The W53 panic edge's message and Location constants
    /// materialize through it; the pointer reloc rides
    /// [`crate::ingot::RelocKind::RodataPtr`].
    RodataRef = 17,
    /// `panic(a, b, imm)` — the W53 overflow edge's diverging call to the
    /// stock panic body through the GOT-indirect seam:
    /// [`crate::ingot::RelocKind::GotIndirectCall`] names the foreign
    /// symbol ([`panic_extern_symbol`]), `a` carries the message pointer,
    /// `b` the Location pointer, `imm` the message length. No dst; the
    /// call never returns — the block's trailing join is the unreachable
    /// structural branch.
    PanicCall = 18,
    /// `dst = a << b` — the W56 D-04 v4 sub-order's variable left shift
    /// (the x86-64 SHL-by-CL form, the `AArch64` LSLV). Pure: the debug
    /// overflow edge (`b >= 64`) does not ride the machine op — the MIR
    /// assert's in-range condition branches over the W53 panic call
    /// beside it, so the shift itself never wraps silently.
    Shl = 19,
    /// `dst = a >> b` — the variable right shift (the x86-64 SHR-by-CL
    /// form, the `AArch64` LSRV) beside [`Op::Shl`]; the same W53 panic
    /// path guards its count edge.
    Shr = 20,
    /// `dst = a & b` — the W54 D-04 v3 sub-order's pure word AND (the
    /// bitwise trio's second leg; no overflow edge, no panic path).
    /// Discriminant 21: the merge reconciliation's renumber — the lost W54
    /// authored And=19/Or=20, and W56's landed Shl/Shr now own 19/20, so
    /// the trio rides the next free codes (never reusing 19/20).
    And = 21,
    /// `dst = a | b` — the W54 D-04 v3 sub-order's pure word OR (the
    /// bitwise trio's third leg; no overflow edge, no panic path).
    Or = 22,
    /// `dst = a / b` — the W57 D-04 v5 sub-order's signed word division
    /// (the x86-64 IDIV fixed-register form, the `AArch64` SDIV). Impure:
    /// the machine op itself traps on a zero divisor, and the covered MIR
    /// bodies guard BOTH edges — the zero divisor and the `i64::MIN / -1`
    /// overflow — through the W53 panic path before the op runs, so the
    /// `-O2` passes may neither merge nor hoist it.
    Div = 23,
    /// `dst = a % b` — the signed word remainder beside [`Op::Div`] (the
    /// RDX word after the same IDIV; the `AArch64` form rides MSUB over
    /// the quotient). Impure with the same two guarded edges.
    Rem = 24,
    /// `dst = (a == b) as u64` — the W65 D-04 v7 comparison sub-order's
    /// equality word (x86-64 CMP + SETE, `AArch64` SUBS + CSET EQ). Pure:
    /// the 0/1 word is a function of the operands alone.
    CmpEq = 25,
    /// `dst = (a != b) as u64` beside [`Op::CmpEq`] (SETNE / CSET NE).
    CmpNe = 26,
    /// `dst = (a <= b) as u64` beside [`Op::CmpEq`] (signed SETLE /
    /// CSET LE).
    CmpLe = 27,
    /// `dst = (a > b) as u64` beside [`Op::CmpEq`] (signed SETG /
    /// CSET GT).
    CmpGt = 28,
    /// `dst = (a >= b) as u64` beside [`Op::CmpEq`] (signed SETGE /
    /// CSET GE).
    CmpGe = 29,
    /// `dst = !a` — the W81 D-04 v8 sub-order's pure word bitwise NOT
    /// (x86-64 MOV + NOT, `AArch64` MVN). Pure: the inverted word is a
    /// function of the operand alone.
    Not = 30,
    /// `dst = a >> b` — the W123 D-04 v9 sub-order's ARITHMETIC right
    /// shift (x86-64 SAR-by-CL, `AArch64` ASRV), the sign-propagating
    /// twin of [`Op::Shr`]. Pure: the shifted word is a function of the
    /// operands alone. The MIR integer casts use it to sign-extend a
    /// narrow signed value into the canonical 64-bit word.
    Sar = 31,
    /// `dst = φ(...)` — the W125 control-flow join value. It emits no
    /// machine instruction: the definition is the register the incoming
    /// edge moves write. The `aux`/operand fields are unused.
    Phi = 32,
    /// Move one predecessor's value into a join's [`Op::Phi`] value:
    /// `imm` names the phi handle and `a` names the incoming handle. It
    /// has no dst (the move writes the phi's fixed register on that
    /// edge) and stands before its block's terminator.
    PhiMove = 33,
}

impl Op {
    /// Numeric discriminant written into [`Inst::op`].
    #[must_use]
    pub const fn code(self) -> u32 {
        self as u32
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Nop),
            1 => Some(Self::Const),
            2 => Some(Self::Add),
            3 => Some(Self::Sub),
            4 => Some(Self::Mul),
            5 => Some(Self::CmpLt),
            6 => Some(Self::Load),
            7 => Some(Self::Store),
            8 => Some(Self::Check),
            9 => Some(Self::Call),
            10 => Some(Self::Br),
            11 => Some(Self::Bz),
            12 => Some(Self::Ret),
            13 => Some(Self::Xor),
            14 => Some(Self::AddOv),
            15 => Some(Self::SubOv),
            16 => Some(Self::MulOv),
            17 => Some(Self::RodataRef),
            18 => Some(Self::PanicCall),
            19 => Some(Self::Shl),
            20 => Some(Self::Shr),
            21 => Some(Self::And),
            22 => Some(Self::Or),
            23 => Some(Self::Div),
            24 => Some(Self::Rem),
            25 => Some(Self::CmpEq),
            26 => Some(Self::CmpNe),
            27 => Some(Self::CmpLe),
            28 => Some(Self::CmpGt),
            29 => Some(Self::CmpGe),
            30 => Some(Self::Not),
            31 => Some(Self::Sar),
            32 => Some(Self::Phi),
            33 => Some(Self::PhiMove),
            _ => None,
        }
    }

    /// Whether the op reads the `a` operand.
    #[must_use]
    pub const fn reads_a(self) -> bool {
        match self {
            Self::Nop | Self::Const | Self::Br | Self::RodataRef | Self::Phi => false,
            Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Xor
            | Self::And
            | Self::Or
            | Self::Shl
            | Self::Shr
            | Self::Sar
            | Self::CmpLt
            | Self::CmpEq
            | Self::CmpNe
            | Self::CmpLe
            | Self::CmpGt
            | Self::CmpGe
            | Self::Load
            | Self::Store
            | Self::Check
            | Self::Call
            | Self::Bz
            | Self::Ret
            | Self::AddOv
            | Self::SubOv
            | Self::MulOv
            | Self::Div
            | Self::Rem
            | Self::Not
            | Self::PhiMove
            | Self::PanicCall => true,
        }
    }

    /// Whether the op reads the `b` operand.
    #[must_use]
    pub const fn reads_b(self) -> bool {
        match self {
            Self::Nop
            | Self::Const
            | Self::Br
            | Self::Bz
            | Self::Ret
            | Self::Load
            | Self::RodataRef
            | Self::Not
            | Self::Phi
            | Self::PhiMove => false,
            Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Xor
            | Self::And
            | Self::Or
            | Self::Shl
            | Self::Shr
            | Self::Sar
            | Self::CmpLt
            | Self::CmpEq
            | Self::CmpNe
            | Self::CmpLe
            | Self::CmpGt
            | Self::CmpGe
            | Self::Store
            | Self::Check
            | Self::Call
            | Self::AddOv
            | Self::MulOv
            | Self::SubOv
            | Self::Div
            | Self::Rem
            | Self::PanicCall => true,
        }
    }

    /// Whether the op defines a value (its `dst`).
    #[must_use]
    pub const fn defines_dst(self) -> bool {
        matches!(
            self,
            Self::Const
                | Self::Add
                | Self::Sub
                | Self::Mul
                | Self::Xor
                | Self::And
                | Self::Or
                | Self::Shl
                | Self::Shr
                | Self::Sar
                | Self::CmpLt
                | Self::CmpEq
                | Self::CmpNe
                | Self::CmpLe
                | Self::CmpGt
                | Self::CmpGe
                | Self::Load
                | Self::Call
                | Self::AddOv
                | Self::SubOv
                | Self::MulOv
                | Self::Div
                | Self::Rem
                | Self::Not
                | Self::RodataRef
                | Self::Phi
        )
    }

    /// Whether the op ends its block (§2.4.3 control flow).
    #[must_use]
    pub const fn is_terminator(self) -> bool {
        matches!(self, Self::Br | Self::Bz | Self::Ret)
    }

    /// The ops whose effect depends on how many times they run — the set
    /// the `-O2` passes ([`crate::passes`]) may neither merge nor hoist.
    #[must_use]
    pub const fn is_impure(self) -> bool {
        matches!(
            self,
            Self::Load
                | Self::Store
                | Self::Call
                | Self::Check
                | Self::PanicCall
                // The W57 division: the machine op traps on the zero
                // divisor (and the i64::MIN / -1 word), so a covered body's
                // edges ride the W53 panic path and the passes never
                // treat the op as a function of its operands alone.
                | Self::Div
                | Self::Rem
        )
    }
}

/// One Forge SSA instruction: the fixed 32-byte record §2.4.3 pins.
///
/// `bytemuck::Pod+Zeroable` so a body moves as a flat slice exactly like the
/// ingot header — no deserialize. The fields a given op does not use are
/// zero; [`Op`] documents which operands each op reads and whether it
/// defines `dst`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct Inst {
    /// The [`Op`] discriminant.
    pub op: u32,
    /// The block the instruction sits in. Blocks are contiguous ascending
    /// runs; a block ends at its terminator ([`Op::Br`], [`Op::Bz`],
    /// [`Op::Ret`]).
    pub block: u32,
    /// 64-bit immediate: the [`Op::Const`] value, the [`Op::Br`]/[`Op::Bz`]
    /// target block, or the [`Op::Call`] callee symbol. Aligned to 8 so the
    /// record carries no padding.
    pub imm: u64,
    /// The value the op defines, or [`NO_VALUE`] when it defines none.
    pub dst: u32,
    /// First operand: a value handle (or, for [`Op::Br`], unused).
    pub a: u32,
    /// Second operand: a value handle.
    pub b: u32,
    /// Reserved for op-specific extension; always zero on this seam.
    pub aux: u32,
}

const _: () = {
    assert!(core::mem::size_of::<Inst>() == INST_BYTES);
    assert!(core::mem::offset_of!(Inst, op) == 0);
    assert!(core::mem::offset_of!(Inst, block) == 4);
    assert!(core::mem::offset_of!(Inst, imm) == 8);
    assert!(core::mem::offset_of!(Inst, dst) == 16);
    assert!(core::mem::offset_of!(Inst, a) == 20);
    assert!(core::mem::offset_of!(Inst, b) == 24);
    assert!(core::mem::offset_of!(Inst, aux) == 28);
};

impl Inst {
    /// The opcode, or `None` when the stored discriminant is unknown.
    #[must_use]
    pub const fn op_enum(self) -> Option<Op> {
        Op::from_code(self.op)
    }

    /// The handle the instruction defines, when its op defines one.
    #[must_use]
    pub const fn defines(&self) -> Option<u32> {
        match Op::from_code(self.op) {
            Some(op) if op.defines_dst() => Some(self.dst),
            _ => None,
        }
    }

    /// Rewrite the defined handle (the `-O2` passes re-number bodies).
    #[must_use]
    pub const fn with_dst(self, dst: u32) -> Self {
        let mut inst = self;
        inst.dst = dst;
        inst
    }

    /// Rewrite the `a` operand.
    #[must_use]
    pub const fn with_a(self, a: u32) -> Self {
        let mut inst = self;
        inst.a = a;
        inst
    }

    /// Rewrite the `b` operand.
    #[must_use]
    pub const fn with_b(self, b: u32) -> Self {
        let mut inst = self;
        inst.b = b;
        inst
    }

    /// A [`Op::Nop`] in `block`.
    #[must_use]
    pub const fn nop(block: u32) -> Self {
        Self {
            op: Op::Nop.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a: 0,
            b: 0,
            aux: 0,
        }
    }

    /// A [`Op::Const`] in `block` defining `imm`.
    #[must_use]
    pub const fn const_(block: u32, imm: u64) -> Self {
        Self {
            op: Op::Const.code(),
            block,
            imm,
            dst: NO_VALUE,
            a: 0,
            b: 0,
            aux: 0,
        }
    }

    /// A binary arithmetic op (`Add`/`Sub`/`Mul`) in `block` over `a`, `b`.
    #[must_use]
    pub const fn add(block: u32, a: u32, b: u32) -> Self {
        Self {
            op: Op::Add.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a,
            b,
            aux: 0,
        }
    }

    /// A [`Op::Sub`] in `block` over `a`, `b`.
    #[must_use]
    pub const fn sub(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Sub.code();
        inst
    }

    /// A [`Op::Mul`] in `block` over `a`, `b`.
    #[must_use]
    pub const fn mul(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Mul.code();
        inst
    }

    /// A [`Op::Xor`] in `block` over `a`, `b`.
    #[must_use]
    pub const fn xor(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Xor.code();
        inst
    }

    /// A [`Op::Shl`] in `block` over `a`, `b`.
    #[must_use]
    pub const fn shl(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Shl.code();
        inst
    }

    /// A [`Op::Shr`] in `block` over `a`, `b`.
    #[must_use]
    pub const fn shr(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Shr.code();
        inst
    }

    /// A [`Op::Sar`] in `block` over `a`, `b` (the W123 arithmetic
    /// right shift).
    #[must_use]
    pub const fn sar(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Sar.code();
        inst
    }

    /// A [`Op::Phi`] in `block` — the handle is assigned by [`Body::push`].
    #[must_use]
    pub const fn phi(block: u32) -> Self {
        Self {
            op: Op::Phi.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a: 0,
            b: 0,
            aux: 0,
        }
    }

    /// A [`Op::PhiMove`] in `block` writing `incoming` into the phi handle
    /// `phi` (stored in `imm`).
    #[must_use]
    pub const fn phi_move(block: u32, phi: u32, incoming: u32) -> Self {
        Self {
            op: Op::PhiMove.code(),
            block,
            imm: phi as u64,
            dst: NO_VALUE,
            a: incoming,
            b: 0,
            aux: 0,
        }
    }

    /// A [`Op::And`] in `block` over `a`, `b` (the W54 trio).
    #[must_use]
    pub const fn and(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::And.code();
        inst
    }

    /// A [`Op::Or`] in `block` over `a`, `b` (the W54 trio).
    #[must_use]
    pub const fn or(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Or.code();
        inst
    }

    /// A [`Op::Div`] in `block` over `a`, `b` (the W57 signed word
    /// division — both MIR edges ride the W53 panic path before it runs).
    #[must_use]
    pub const fn div(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Div.code();
        inst
    }

    /// A [`Op::Rem`] in `block` over `a`, `b` (the W57 signed word
    /// remainder beside [`Op::Div`]).
    #[must_use]
    pub const fn rem(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::Rem.code();
        inst
    }

    /// A [`Op::AddOv`] in `block` reading the overflow flag of `a`, `b`.
    #[must_use]
    pub const fn add_ov(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::AddOv.code();
        inst
    }

    /// A [`Op::SubOv`] in `block` reading the overflow flag of `a`, `b`.
    #[must_use]
    pub const fn sub_ov(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::SubOv.code();
        inst
    }

    /// A [`Op::MulOv`] in `block` reading the overflow flag of `a`, `b`.
    #[must_use]
    pub const fn mul_ov(block: u32, a: u32, b: u32) -> Self {
        let mut inst = Self::add(block, a, b);
        inst.op = Op::MulOv.code();
        inst
    }

    /// A [`Op::CmpLt`] in `block` comparing `a`, `b`.
    #[must_use]
    pub const fn cmp_lt(block: u32, a: u32, b: u32) -> Self {
        Self {
            op: Op::CmpLt.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a,
            b,
            aux: 0,
        }
    }

    /// A [`Op::CmpEq`] in `block` comparing `a`, `b`.
    #[must_use]
    pub const fn cmp_eq(block: u32, a: u32, b: u32) -> Self {
        Self::cmp_lt(block, a, b).with_op(Op::CmpEq)
    }

    /// A [`Op::CmpNe`] in `block` comparing `a`, `b`.
    #[must_use]
    pub const fn cmp_ne(block: u32, a: u32, b: u32) -> Self {
        Self::cmp_lt(block, a, b).with_op(Op::CmpNe)
    }

    /// A [`Op::CmpLe`] in `block` comparing `a`, `b`.
    #[must_use]
    pub const fn cmp_le(block: u32, a: u32, b: u32) -> Self {
        Self::cmp_lt(block, a, b).with_op(Op::CmpLe)
    }

    /// A [`Op::CmpGt`] in `block` comparing `a`, `b`.
    #[must_use]
    pub const fn cmp_gt(block: u32, a: u32, b: u32) -> Self {
        Self::cmp_lt(block, a, b).with_op(Op::CmpGt)
    }

    /// A [`Op::CmpGe`] in `block` comparing `a`, `b`.
    #[must_use]
    pub const fn cmp_ge(block: u32, a: u32, b: u32) -> Self {
        Self::cmp_lt(block, a, b).with_op(Op::CmpGe)
    }

    /// A [`Op::Not`] in `block` over `a` (the W81 bitwise complement).
    #[must_use]
    pub const fn not(block: u32, a: u32) -> Self {
        Self {
            op: Op::Not.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a,
            b: 0,
            aux: 0,
        }
    }

    const fn with_op(mut self, op: Op) -> Self {
        self.op = op.code();
        self
    }

    /// A [`Op::Load`] in `block` reading through pointer `addr`.
    #[must_use]
    pub const fn load(block: u32, addr: u32) -> Self {
        Self {
            op: Op::Load.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a: addr,
            b: 0,
            aux: 0,
        }
    }

    /// A [`Op::Store`] in `block` writing `val` through pointer `addr`.
    #[must_use]
    pub const fn store(block: u32, addr: u32, val: u32) -> Self {
        Self {
            op: Op::Store.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a: addr,
            b: val,
            aux: 0,
        }
    }

    /// A [`Op::Check`] in `block` trapping unless `val < limit`.
    #[must_use]
    pub const fn check(block: u32, val: u32, limit: u32) -> Self {
        Self {
            op: Op::Check.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a: val,
            b: limit,
            aux: 0,
        }
    }

    /// A [`Op::Call`] in `block` calling `symbol(a, b)` into `dst`.
    #[must_use]
    pub const fn call(block: u32, symbol: u64, a: u32, b: u32) -> Self {
        Self {
            op: Op::Call.code(),
            block,
            imm: symbol,
            dst: NO_VALUE,
            a,
            b,
            aux: 0,
        }
    }

    /// A [`Op::Br`] in `block` jumping to `target`.
    #[must_use]
    pub fn br(block: u32, target: u32) -> Self {
        Self {
            op: Op::Br.code(),
            block,
            imm: u64::from(target),
            dst: NO_VALUE,
            a: 0,
            b: 0,
            aux: 0,
        }
    }

    /// A [`Op::Bz`] in `block` jumping to `target` when `cond == 0`.
    #[must_use]
    pub fn bz(block: u32, cond: u32, target: u32) -> Self {
        Self {
            op: Op::Bz.code(),
            block,
            imm: u64::from(target),
            dst: NO_VALUE,
            a: cond,
            b: 0,
            aux: 0,
        }
    }

    /// A [`Op::RodataRef`] in `block` pointing at rodata byte `offset`.
    #[must_use]
    pub const fn rodata_ref(block: u32, offset: u64) -> Self {
        Self {
            op: Op::RodataRef.code(),
            block,
            imm: offset,
            dst: NO_VALUE,
            a: 0,
            b: 0,
            aux: 0,
        }
    }

    /// A [`Op::PanicCall`] in `block`: the stock panic body through the
    /// GOT-indirect seam, called with the message pointer `msg`, the
    /// Location pointer `loc`, and the message length `len`. The call
    /// never returns.
    #[must_use]
    pub const fn panic_call(block: u32, msg: u32, loc: u32, len: u64) -> Self {
        Self {
            op: Op::PanicCall.code(),
            block,
            imm: len,
            dst: NO_VALUE,
            a: msg,
            b: loc,
            aux: 0,
        }
    }

    /// A [`Op::Ret`] in `block` returning `val`.
    #[must_use]
    pub const fn ret(block: u32, val: u32) -> Self {
        Self {
            op: Op::Ret.code(),
            block,
            imm: 0,
            dst: NO_VALUE,
            a: val,
            b: 0,
            aux: 0,
        }
    }
}

/// A Forge SSA body: `arity` incoming arguments (handles `0..arity`) followed
/// by pushed instructions in block order.
///
/// Every `push` hands out the next free `u32` handle — SSA by construction:
/// a handle is defined exactly once, at the instruction that produced it,
/// and every operand names a handle defined earlier ([`verify`] holds the
/// rule even for bodies built through the raw mutation levers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    arity: u32,
    next: u32,
    insts: Vec<Inst>,
    /// The body's rodata bytes — the W53 panic edges' message strings and
    /// Location records. Offsets are byte positions in this buffer; a
    /// [`Op::RodataRef`] names one and the ingot tiling appends it.
    rodata: Vec<u8>,
    /// RODATA-relative pointer patches: a [`crate::ingot::RelocKind::DataPtr`]
    /// record's `code_off` names the rodata offset of the pointer word,
    /// `target` the rodata offset it points at (the Location record's
    /// file pointer rides it).
    data_relocs: Vec<crate::ingot::Reloc>,
}

impl Body {
    /// A body taking `arity` incoming arguments (handles `0..arity`).
    ///
    /// # Panics
    ///
    /// Panics when `arity` exceeds [`MAX_ARGS`] — the prologue moves each
    /// arriving argument out of the two call-argument registers, so a body
    /// with more arguments has nowhere to arrive.
    #[must_use]
    pub fn new(arity: u32) -> Self {
        assert!(
            usize::try_from(arity).is_ok_and(|a| a <= MAX_ARGS),
            "a Forge body takes at most {MAX_ARGS} arguments"
        );
        Self {
            arity,
            next: arity,
            insts: Vec::new(),
            rodata: Vec::new(),
            data_relocs: Vec::new(),
        }
    }

    /// The incoming-argument count.
    #[must_use]
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// The next handle `push` would hand out — the SSA value count.
    #[must_use]
    pub const fn values(&self) -> u32 {
        self.next
    }

    /// The instructions in block order.
    #[must_use]
    pub fn insts(&self) -> &[Inst] {
        &self.insts
    }

    /// The body's rodata bytes (the W53 panic edges' constants).
    #[must_use]
    pub fn rodata(&self) -> &[u8] {
        &self.rodata
    }

    /// Append bytes to the body's rodata; returns the byte offset the
    /// bytes landed at.
    pub fn push_rodata(&mut self, bytes: &[u8]) -> u64 {
        let offset = u64::try_from(self.rodata.len()).unwrap_or(u64::MAX);
        self.rodata.extend_from_slice(bytes);
        offset
    }

    /// Pad the rodata to an 8-byte boundary.
    pub fn align_rodata(&mut self) {
        while self.rodata.len() % 8 != 0 {
            self.rodata.push(0);
        }
    }

    /// The rodata-relative pointer patches (the Location record's file
    /// pointer).
    #[must_use]
    pub fn data_relocs(&self) -> &[crate::ingot::Reloc] {
        &self.data_relocs
    }

    /// Record a rodata-relative pointer patch: the 64-bit word at rodata
    /// offset `site` patches to rodata offset `target` at link time.
    pub fn push_data_reloc(&mut self, site: u64, target: u64) {
        let code_off = u32::try_from(site).unwrap_or(u32::MAX);
        self.data_relocs.push(crate::ingot::Reloc::new(
            code_off,
            crate::ingot::RelocKind::DataPtr,
            target,
        ));
    }

    /// The mutable instruction slice: the harness lever the planted-bug
    /// controls (§3.7) mutate through. Every mutation must keep the body
    /// verifiable or [`verify`] will say so.
    pub fn insts_mut(&mut self) -> &mut [Inst] {
        &mut self.insts
    }

    /// Reserve the next free handle without pushing — the `-O2` passes
    /// splice instructions with pre-chosen handles through
    /// [`Body::insert_raw`].
    pub fn alloc_handle(&mut self) -> u32 {
        let handle = self.next;
        self.next = self.next.saturating_add(1);
        handle
    }

    /// Push an instruction whose defining handle is assigned here; returns
    /// the handle, or [`NO_VALUE`] when the op defines none.
    pub fn push(&mut self, inst: Inst) -> u32 {
        let mut inst = inst;
        if Op::from_code(inst.op).is_some_and(Op::defines_dst) {
            let handle = self.alloc_handle();
            inst.dst = handle;
            self.insts.push(inst);
            handle
        } else {
            inst.dst = NO_VALUE;
            self.insts.push(inst);
            NO_VALUE
        }
    }

    /// Insert an instruction at position `at`, keeping its pre-chosen
    /// handle: the counter never moves, so a later push cannot alias it.
    pub fn insert_raw(&mut self, at: usize, inst: Inst) {
        if let Some(dst) = inst.defines() {
            self.next = self.next.max(dst.saturating_add(1));
        }
        self.insts.insert(at, inst);
    }

    /// Remove and return the instruction at position `at`.
    pub fn remove(&mut self, at: usize) -> Option<Inst> {
        if at < self.insts.len() {
            Some(self.insts.remove(at))
        } else {
            None
        }
    }

    /// Drop every instruction the predicate rejects, keeping the order of
    /// the rest — the `-O2` passes' removal primitive.
    pub fn retain(&mut self, keep: impl FnMut(&Inst) -> bool) {
        self.insts.retain(keep);
    }
}

/// An invariant the SSA verifier or the register allocator found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgeViolation {
    /// An instruction's op discriminant does not name an [`Op`].
    UnknownOpcode,
    /// A handle was defined twice — SSA assigns each value once.
    DoubleAssign,
    /// An operand names a handle nothing defines.
    DanglingHandle,
    /// An operand names a handle defined at or after the reading
    /// instruction — SSA reads reach backwards.
    ReadBeforeDef,
    /// A block did not end with its terminator, or code followed a
    /// terminator inside a block.
    MissingTerminator,
    /// A branch names a block the body does not contain.
    UnknownBlock,
    /// The body takes more arriving arguments than the two call-argument
    /// registers this seam's mini-ABI reserves.
    TooManyArgs,
    /// Live values exceeded the eight allocatable registers.
    RegisterPressure,
    /// Two live values shared a register: the allocator ignored live
    /// ranges (§3.7 planted control).
    RegisterOverwrite,
    /// A branch's offset does not fit its immediate field.
    BranchOutOfRange,
}

/// Verify a body's SSA and block shape. §2.4.3's IR is SSA ("MIR → Forge
/// SSA IR"): every handle is defined exactly once, every operand names a
/// handle defined strictly earlier, every block ends at its terminator, and
/// every branch names a contained block. Returns every violation in
/// detection order; an empty vector means the body is emit-ready.
#[must_use]
pub fn verify(body: &Body) -> Vec<ForgeViolation> {
    let mut violations = Vec::new();
    if usize::try_from(body.arity).is_ok_and(|a| a > MAX_ARGS) {
        violations.push(ForgeViolation::TooManyArgs);
    }
    // Pass one: collect every definition (SSA single assignment), so pass
    // two checks reads against the complete map and a forward reference is
    // a read-before-def, not a dangling handle.
    let mut def_at: BTreeMap<u32, usize> = BTreeMap::new();
    for (position, inst) in body.insts.iter().enumerate() {
        let Some(op) = inst.op_enum() else {
            violations.push(ForgeViolation::UnknownOpcode);
            continue;
        };
        if op.defines_dst() {
            if def_at.insert(inst.dst, position).is_some() {
                violations.push(ForgeViolation::DoubleAssign);
            }
        } else if inst.dst != NO_VALUE {
            violations.push(ForgeViolation::DoubleAssign);
        }
    }
    for (position, inst) in body.insts.iter().enumerate() {
        let Some(op) = inst.op_enum() else {
            continue;
        };
        // Operand rules: a read names a defined handle, strictly earlier.
        for (reads, operand) in [(op.reads_a(), inst.a), (op.reads_b(), inst.b)] {
            if !reads {
                continue;
            }
            let is_arg = operand < body.arity;
            match def_at.get(&operand) {
                Some(&def) if def >= position => {
                    violations.push(ForgeViolation::ReadBeforeDef);
                }
                Some(_) => {}
                None => {
                    if !is_arg {
                        violations.push(ForgeViolation::DanglingHandle);
                    }
                }
            }
        }
        if op == Op::PhiMove {
            let target = u32::try_from(inst.imm).ok();
            let is_phi = target
                .and_then(|handle| def_at.get(&handle))
                .is_some_and(|&def| body.insts[def].op_enum() == Some(Op::Phi));
            if !is_phi {
                violations.push(ForgeViolation::DanglingHandle);
            }
        }
    }
    // Block rules: every block ends at its terminator; branches name
    // contained blocks.
    let mut blocks: BTreeSet<u32> = BTreeSet::new();
    for inst in &body.insts {
        blocks.insert(inst.block);
    }
    let mut current: Option<u32> = None;
    let mut terminated = true;
    for inst in &body.insts {
        if current != Some(inst.block) {
            if let Some(previous) = current {
                if !terminated {
                    violations.push(ForgeViolation::MissingTerminator);
                }
                if inst.block <= previous {
                    violations.push(ForgeViolation::MissingTerminator);
                }
            }
            current = Some(inst.block);
            terminated = false;
        } else if terminated {
            // Code after a terminator inside the same block.
            violations.push(ForgeViolation::MissingTerminator);
        }
        if inst.op_enum().is_some_and(Op::is_terminator) {
            terminated = true;
        }
        if inst
            .op_enum()
            .is_some_and(|op| matches!(op, Op::Br | Op::Bz))
        {
            let named = u32::try_from(inst.imm).ok();
            if named.is_none_or(|target| !blocks.contains(&target)) {
                violations.push(ForgeViolation::UnknownBlock);
            }
        }
    }
    if !terminated {
        violations.push(ForgeViolation::MissingTerminator);
    }
    violations
}

/// The register allocation one body got: handle → register index over the
/// eight allocatable registers, the peak pressure, and any violation the
/// allocator's own liveness check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alloc {
    assigns: BTreeMap<u32, u32>,
    pressure: usize,
    /// Violations the allocation committed ([`ForgeViolation::RegisterPressure`]
    /// when live values exceeded [`REGISTERS`]).
    pub violations: Vec<ForgeViolation>,
}

impl Alloc {
    /// The register index a handle was bound to, when it was allocated.
    #[must_use]
    pub fn reg_of(&self, handle: u32) -> Option<u32> {
        self.assigns.get(&handle).copied()
    }

    /// The peak number of simultaneously-live values.
    #[must_use]
    pub const fn pressure(&self) -> usize {
        self.pressure
    }
}

/// Per-handle live range: defined at `def` (0 for the incoming arguments,
/// which live from the prologue), last read at `last_use`.
#[derive(Clone, Copy)]
struct LiveRange {
    def: usize,
    last_use: usize,
}

/// The live ranges of every value in the body: one per handle below
/// [`Body::values`]. Handles nothing reads stay live for one position.
fn live_ranges(body: &Body) -> Vec<LiveRange> {
    let values = usize::try_from(body.values()).unwrap_or(usize::MAX);
    let mut ranges = vec![
        LiveRange {
            def: 0,
            last_use: 0,
        };
        values
    ];
    for (position, inst) in body.insts().iter().enumerate() {
        let Some(op) = inst.op_enum() else {
            continue;
        };
        if op.reads_a() {
            let h = usize::try_from(inst.a).unwrap_or(usize::MAX);
            if h < values {
                ranges[h].last_use = ranges[h].last_use.max(position);
            }
        }
        if op.reads_b() {
            let h = usize::try_from(inst.b).unwrap_or(usize::MAX);
            if h < values {
                ranges[h].last_use = ranges[h].last_use.max(position);
            }
        }
        if let Some(dst) = inst.defines() {
            let h = usize::try_from(dst).unwrap_or(usize::MAX);
            if h < values {
                ranges[h].def = position;
                ranges[h].last_use = ranges[h].last_use.max(position);
            }
        }
    }
    for (position, inst) in body.insts().iter().enumerate() {
        if inst.op_enum() != Some(Op::PhiMove) {
            continue;
        }
        if let Ok(target) = u32::try_from(inst.imm) {
            let h = usize::try_from(target).unwrap_or(usize::MAX);
            if h < values {
                ranges[h].last_use = ranges[h].last_use.max(position);
                ranges[h].def = ranges[h].def.min(position);
            }
        }
    }
    extend_ranges_across_cfg(body, &mut ranges);
    ranges
}

/// Widen every handle's linear live range across the CFG's blocks: a
/// value live in a loop (the loop-invariant argument read on every
/// iteration) must stay reserved through the back edge, not merely until
/// its last textual use. The block liveness uses the Forge successor
/// edges (a `Bz` falls through to the next physical block).
struct CfgUseDef {
    block_bounds: BTreeMap<u32, (usize, usize)>,
    ordered: Vec<u32>,
    uses: BTreeMap<u32, Vec<bool>>,
    defs: BTreeMap<u32, Vec<bool>>,
    successors_of: BTreeMap<u32, Vec<u32>>,
}

fn cfg_use_def(body: &Body, values: usize) -> CfgUseDef {
    let mut block_bounds: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
    let mut ordered: Vec<u32> = Vec::new();
    for (position, inst) in body.insts().iter().enumerate() {
        if let Some(bounds) = block_bounds.get_mut(&inst.block) {
            bounds.1 = position;
        } else {
            block_bounds.insert(inst.block, (position, position));
            ordered.push(inst.block);
        }
    }
    let mut uses: BTreeMap<u32, Vec<bool>> = BTreeMap::new();
    let mut defs: BTreeMap<u32, Vec<bool>> = BTreeMap::new();
    let mut successors_of: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (index, &block) in ordered.iter().enumerate() {
        let (start, end) = block_bounds[&block];
        let mut block_uses = vec![false; values];
        let mut block_defs = vec![false; values];
        for inst in &body.insts()[start..=end] {
            let Some(op) = inst.op_enum() else {
                continue;
            };
            if op.reads_a()
                && let Ok(h) = usize::try_from(inst.a)
                && h < values
            {
                block_uses[h] = true;
            }
            if op.reads_b()
                && let Ok(h) = usize::try_from(inst.b)
                && h < values
            {
                block_uses[h] = true;
            }
            if op == Op::PhiMove
                && let Ok(target) = u32::try_from(inst.imm)
                && let Ok(h) = usize::try_from(target)
                && h < values
            {
                block_uses[h] = true;
            }
            if let Some(dst) = inst.defines()
                && let Ok(h) = usize::try_from(dst)
                && h < values
            {
                block_defs[h] = true;
            }
            if let Ok(target) = u32::try_from(inst.imm)
                && block_bounds.contains_key(&target)
            {
                if op == Op::Br {
                    successors_of.entry(block).or_default().push(target);
                } else if op == Op::Bz {
                    successors_of.entry(block).or_default().push(target);
                    if let Some(&next) = ordered.get(index + 1) {
                        successors_of.entry(block).or_default().push(next);
                    }
                }
            }
        }
        for index in 0..values {
            if block_defs[index] {
                block_uses[index] = false;
            }
        }
        uses.insert(block, block_uses);
        defs.insert(block, block_defs);
    }
    CfgUseDef {
        block_bounds,
        ordered,
        uses,
        defs,
        successors_of,
    }
}

fn cfg_live_sets(
    cfg: &CfgUseDef,
    values: usize,
) -> (BTreeMap<u32, Vec<bool>>, BTreeMap<u32, Vec<bool>>) {
    let mut live_in: BTreeMap<u32, Vec<bool>> = cfg
        .ordered
        .iter()
        .map(|&block| (block, vec![false; values]))
        .collect();
    let mut live_out: BTreeMap<u32, Vec<bool>> = live_in.clone();
    loop {
        let mut changed = false;
        for &block in cfg.ordered.iter().rev() {
            let mut out = vec![false; values];
            for successor in cfg.successors_of.get(&block).map_or(&[][..], Vec::as_slice) {
                if let Some(successor_in) = live_in.get(successor) {
                    for index in 0..values {
                        out[index] |= successor_in[index];
                    }
                }
            }
            let mut next = cfg
                .uses
                .get(&block)
                .cloned()
                .unwrap_or_else(|| vec![false; values]);
            let block_defs = cfg
                .defs
                .get(&block)
                .cloned()
                .unwrap_or_else(|| vec![false; values]);
            for index in 0..values {
                if out[index] && !block_defs[index] {
                    next[index] = true;
                }
            }
            if live_in.get(&block) != Some(&next) || live_out.get(&block) != Some(&out) {
                live_in.insert(block, next);
                live_out.insert(block, out);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (live_in, live_out)
}

/// Widen every handle's linear live range across the CFG's backward edges:
/// a value live in a loop (the loop-invariant argument read on every
/// iteration) must stay reserved through the back edge, not merely until
/// its last textual use.
fn extend_ranges_across_cfg(body: &Body, ranges: &mut [LiveRange]) {
    let values = ranges.len();
    let cfg = cfg_use_def(body, values);
    if cfg.ordered.is_empty() {
        return;
    }
    let (live_in, _) = cfg_live_sets(&cfg, values);
    let mut order_of: BTreeMap<u32, usize> = BTreeMap::new();
    for (index, &block) in cfg.ordered.iter().enumerate() {
        order_of.insert(block, index);
    }
    for &block in &cfg.ordered {
        let (start, end) = cfg.block_bounds[&block];
        let block_order = order_of.get(&block).copied().unwrap_or(0);
        for inst in &body.insts()[start..=end] {
            let Some(op) = inst.op_enum() else {
                continue;
            };
            if !matches!(op, Op::Br | Op::Bz) {
                continue;
            }
            let Ok(target) = u32::try_from(inst.imm) else {
                continue;
            };
            let Some(target_order) = order_of.get(&target).copied() else {
                continue;
            };
            if target_order > block_order {
                continue;
            }
            if let Some(target_in) = live_in.get(&target) {
                for (index, &live) in target_in.iter().enumerate() {
                    if live {
                        ranges[index].last_use = ranges[index].last_use.max(end);
                    }
                }
            }
        }
    }
}

/// Allocate registers by linear scan over last-use live ranges: at every
/// definition the allocator takes the lowest free register, freeing every
/// range that ended strictly before it. Args are ordinary values. Pressure
/// above [`REGISTERS`] is [`ForgeViolation::RegisterPressure`] — spilling
/// is the nightly backend's register allocator, not this seam.
#[must_use]
pub fn regalloc(body: &Body) -> Alloc {
    let ranges = live_ranges(body);
    let mut assigns: BTreeMap<u32, u32> = BTreeMap::new();
    let register_count = u32::try_from(REGISTERS).unwrap_or(u32::MAX);
    let mut free: Vec<u32> = (0..register_count).rev().collect();
    let mut live: Vec<(usize, u32)> = Vec::new(); // (last_use, reg)
    let mut pressure = 0_usize;
    let mut violations = Vec::new();

    // Args are defined at the prologue, before the first instruction.
    let arg_count = usize::try_from(body.arity()).unwrap_or(0).min(ranges.len());
    for (handle, range) in ranges.iter().take(arg_count).enumerate() {
        let Some(reg) = free.pop() else {
            violations.push(ForgeViolation::RegisterPressure);
            continue;
        };
        assigns.insert(u32::try_from(handle).unwrap_or(NO_VALUE), reg);
        live.push((range.last_use, reg));
        pressure = pressure.max(live.len());
    }

    let mut phi_at: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
    for inst in body.insts() {
        if inst.op_enum() == Some(Op::Phi) {
            let h = usize::try_from(inst.dst).unwrap_or(usize::MAX);
            if let Some(range) = ranges.get(h) {
                phi_at.entry(range.def).or_default().push(inst.dst);
            }
        }
    }

    for (position, inst) in body.insts().iter().enumerate() {
        // Retire ranges that ended strictly before this position.
        live.retain(|(last_use, reg)| {
            if *last_use < position {
                free.push(*reg);
                free.sort_unstable_by(|a, b| b.cmp(a)); // lowest pops first
                false
            } else {
                let _ = reg;
                true
            }
        });
        if let Some(handles) = phi_at.get(&position) {
            for &handle in handles {
                if assigns.contains_key(&handle) {
                    continue;
                }
                let h = usize::try_from(handle).unwrap_or(usize::MAX);
                let Some(reg) = free.pop() else {
                    violations.push(ForgeViolation::RegisterPressure);
                    continue;
                };
                assigns.insert(handle, reg);
                if let Some(range) = ranges.get(h) {
                    live.push((range.last_use, reg));
                }
                pressure = pressure.max(live.len());
            }
        }
        let Some(dst) = inst.defines() else {
            continue;
        };
        if assigns.contains_key(&dst) {
            continue;
        }
        let h = usize::try_from(dst).unwrap_or(usize::MAX);
        if h >= ranges.len() {
            continue;
        }
        let Some(reg) = free.pop() else {
            violations.push(ForgeViolation::RegisterPressure);
            continue;
        };
        assigns.insert(dst, reg);
        live.push((ranges[h].last_use, reg));
        pressure = pressure.max(live.len());
    }

    // The oracle's liveness-overlap check: no register may hold two values
    // whose live ranges overlap. The linear scan cannot produce one; the
    // lever allocator (§3.7) can, and must be caught.
    violations.extend(overlap_violations(&ranges, &assigns));

    Alloc {
        assigns,
        pressure,
        violations,
    }
}

/// One violation per register the allocation bound to two overlapping
/// live ranges — the bug an allocator that ignores live ranges commits.
fn overlap_violations(ranges: &[LiveRange], assigns: &BTreeMap<u32, u32>) -> Vec<ForgeViolation> {
    let mut collided: Vec<u32> = Vec::new();
    for (first, range_first) in ranges.iter().enumerate() {
        let Some(reg_first) = assigns.get(&u32::try_from(first).unwrap_or(NO_VALUE)) else {
            continue;
        };
        if collided.contains(reg_first) {
            continue;
        }
        for (second, range_second) in ranges.iter().enumerate().skip(first + 1) {
            if assigns.get(&u32::try_from(second).unwrap_or(NO_VALUE)) != Some(reg_first) {
                continue;
            }
            let overlaps = range_second.def <= range_first.last_use
                && range_first.def <= range_second.last_use;
            if overlaps {
                collided.push(*reg_first);
                break;
            }
        }
    }
    let mut violations = Vec::new();
    for _reg in collided {
        violations.push(ForgeViolation::RegisterOverwrite);
    }
    violations
}

/// The signed word distance between two code offsets.
fn word_distance(from: u64, to: u64) -> i64 {
    i64::try_from(to).unwrap_or(0) - i64::try_from(from).unwrap_or(0)
}

/// `AArch64` allocatable registers: index `r` maps to `x(r+2)` — the
/// mini-ABI keeps x0/x1 for arriving/call arguments and x16 for the §2.5.3
/// trampoline, none of which the allocator ever binds.
const fn aarch64_reg(r: u32) -> u32 {
    r + 2
}

/// x86-64 allocatable registers: rbx, rbp, r8–r13 — the mini-ABI keeps
/// rdi/rsi for arriving arguments. The `SysV` call clobber set the allocator
/// must never treat as preserved is rax/rcx/rdx **plus r8–r11** (the W55
/// chained-add defect: a caller value held in r8 was destroyed by a forged
/// callee's own r8 use — the trampoline now saves/restores r8–r11 around
/// every call span, and r12/r13 stay callee-saved through the prologue's
/// pushes).
const X86_REGS: [u8; REGISTERS] = [3, 5, 8, 9, 10, 11, 12, 13];

/// `REX` prefix byte: `w` (64-bit), `r`/`x`/`b` register-extension bits.
fn rex(w: bool, r: bool, b: bool) -> u8 {
    0x40 | (u8::from(w) << 3) | (u8::from(r) << 2) | u8::from(b)
}

/// `ModRM(11, reg, rm)` — register-to-register addressing.
const fn mod_rm(reg: u8, rm: u8) -> u8 {
    0xC0 | ((reg & 0x7) << 3) | (rm & 0x7)
}

/// The byte length one instruction contributes, given its target — the
/// pre-pass that places blocks before the encoders run.
fn inst_bytes(inst: &Inst, target: Target) -> usize {
    let Some(op) = inst.op_enum() else {
        return 0;
    };
    match target {
        Target::AppleSilicon | Target::LinuxArm64 => match op {
            // One word per fixed encoding — the W57 SDIV rides the same
            // single-word weight.
            Op::Nop
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Xor
            | Op::And
            | Op::Or
            | Op::Shl
            | Op::Shr
            | Op::Sar
            | Op::Load
            | Op::Store
            | Op::Br
            | Op::Bz
            | Op::Div
            | Op::Not
            | Op::PhiMove => 4,
            Op::Phi => 0,
            // CmpLt is SUBS + CSET; Ret is the move into x0 plus RET — the
            // value never sits in the return register (x0 is the
            // arriving/call-argument register), so the move is unconditional.
            // The W51 flag ops weigh the same two words: ADDS/SUBS-to-xzr
            // (the discarded-result form that still sets V) plus the CSET
            // VS; MulOv rides SMULH — MUL (dst), SMULH (x17), the SUBS
            // against the sign-extended low half, and the CSET — four words.
            Op::CmpLt
            | Op::CmpEq
            | Op::CmpNe
            | Op::CmpLe
            | Op::CmpGt
            | Op::CmpGe
            | Op::Ret
            | Op::AddOv
            | Op::SubOv
            | Op::Rem => 8,
            Op::MulOv => 16,
            Op::Const => {
                // MOVZ plus a MOVK for every non-zero half above the first.
                let mut words = 1;
                for half in 1..4_u64 {
                    if (inst.imm >> (16 * half)) & 0xFFFF != 0 {
                        words += 1;
                    }
                }
                words * 4
            }
            Op::Check | Op::RodataRef => 12, // SUBS + B.LT + BRK / ADRP+ADD+MOV
            Op::Call => 64, // five save pairs (x29/x30 + x2–x9) + two arg moves + the 12-byte trampoline span + five restore pairs + result move
            // PanicCall: the x29/x30 save pair, the message pointer move,
            // the length MOVZ+MOVK, the Location pointer move, and the
            // 12-byte trampoline span.
            Op::PanicCall => 32,
        },
        Target::LinuxX86_64 => match op {
            Op::Nop => 1,
            Op::Phi => 0,
            Op::Const | Op::Ret => 10, // MOV r64, imm64 / move rax + pops + RET
            // Add/Sub/Xor/And/Or are two-operand (`dst = dst op b`), so the
            // SSA `dst = a op b` moves `a` into `dst` before the op — the
            // same shape IMUL always needed (the fresh-dst defect the W51
            // differential control caught: `ADD dst, b` alone computed
            // garbage + b whenever the destination was not already `a`).
            Op::Add | Op::Sub | Op::Xor | Op::And | Op::Or | Op::Not => 6,
            Op::PhiMove | Op::Load | Op::Store => 3,
            // Shl/Shr: the fresh-dst move of `a` into dst (3), the count
            // move of `b` into CL (3) — the x86-64 variable shift reads
            // its count only from CL — and the shift itself (3). Bz weighs
            // the same nine (TEST + JE rel32).
            Op::Shl | Op::Shr | Op::Sar | Op::Bz => 9,
            // Mul: the move into the destination (3) plus REX 0F AF (4) —
            // IMUL is two-operand, so `dst = a * b` moves `a` into `dst`
            // first. Ret: move into rax + RET — the value never sits in
            // rax (the call-clobbered return register).
            Op::Mul | Op::RodataRef => 7, // IMUL's move+REX / LEA r64, [RIP+disp32]
            Op::Check => 11,              // CMP + JL + UD2
            Op::Br => 5,                  // JMP rel32
            // CmpLt and the W51 flag ops weigh 14 bytes — the move into dst
            // (3), the op (3, or the two-byte-opcode IMUL's 4), SETO (4),
            // and the MOVZX that materializes the flag byte as the 0/1
            // word (4). The W57 Div/Rem weigh the same fourteen: the
            // dividend move into RAX (3), the divisor move into RCX (3),
            // CQO (2), IDIV (3), and the result move out of RAX (Div) or
            // RDX (Rem) (3) — the fixed-register IDIV form.
            Op::CmpLt
            | Op::CmpEq
            | Op::CmpNe
            | Op::CmpLe
            | Op::CmpGt
            | Op::CmpGe
            | Op::AddOv
            | Op::SubOv
            | Op::Div
            | Op::Rem => 14,
            Op::MulOv => 15,
            // Call: the alignment push (1), the two arg moves into the
            // SysV argument registers (3 + 3), the W55 clobber-set saves
            // for r8–r11 (8), the 6-byte indirect-call span, the clobber
            // restores (8), the result move (3), and the alignment pop
            // (1).
            Op::Call => 33,
            // PanicCall: the alignment push (1), the message pointer move
            // (3), the message length movabs (10), the Location pointer
            // move (3), and the 6-byte indirect-call span — the call
            // diverges, so no result move and no pop.
            Op::PanicCall => 23,
        },
    }
}

/// The W51/W65 comparison pair: the discarded-result `SUBS XZR, a, b` (the
/// CMP form) and the CSET folding the inverted condition `inv_cond` into
/// the flag word (the `CSINC Xd, XZR, XZR, <inverted>` shape: LT rides
/// 0xA = GE, EQ rides 0x1 = NE, and so on).
fn encode_aarch64_cmp(out: &mut Vec<u32>, a: u32, b: u32, dst: u32, inv_cond: u32) {
    out.push(0xEB00_0000 | (b << 16) | (a << 5) | 31);
    out.push(0x9A80_0000 | (31 << 16) | (inv_cond << 12) | (1 << 10) | (31 << 5) | dst);
}

/// The CSET-inverted condition for each comparison op (`Op::CmpLt` = GE
/// 0xA, `Op::CmpEq` = NE 0x1, `Op::CmpNe` = EQ 0x0, `Op::CmpLe` = GT 0xC,
/// `Op::CmpGt` = LE 0xD, `Op::CmpGe` = LT 0xB).
const fn aarch64_cmp_cond(op: Op) -> Option<u32> {
    match op {
        Op::CmpLt => Some(0xA),
        Op::CmpEq => Some(0x1),
        Op::CmpNe => Some(0x0),
        Op::CmpLe => Some(0xC),
        Op::CmpGt => Some(0xD),
        Op::CmpGe => Some(0xB),
        _ => None,
    }
}

/// The variable-shift words: `LSLV|LSRV|ASRV Xd, Xn, Xm` — the
/// LLVM-pinned forms (`lsl x0, x0, x1` = 0x9AC12000, `lsr` = 0x9AC12400,
/// the W123 arithmetic shift `asr` = `0x9AC0_2800`).
fn encode_aarch64_shift(out: &mut Vec<u32>, a: u32, b: u32, dst: u32, op: Op) {
    let base = match op {
        Op::Shl => 0x9AC0_2000,
        Op::Shr => 0x9AC0_2400,
        _ => 0x9AC0_2800,
    };
    out.push(base | (b << 16) | (a << 5) | dst);
}

/// The W57 division pair: the quotient's SDIV `Xd, Xa, Xb` word (Div), or
/// — for the remainder — the quotient SDIV into the intra-procedure
/// scratch x17 and the MSUB word computing `dst = a - b * q` (the bytes
/// the W57 pins hold; the arm lane is not-run on the x86-64 hosts).
fn encode_aarch64_div(out: &mut Vec<u32>, a: u32, b: u32, dst: u32, remainder: bool) {
    if !remainder {
        out.push(0x9AC0_0C00 | (b << 16) | (a << 5) | dst);
        return;
    }
    out.push(0x9AC0_0C00 | (b << 16) | (a << 5) | 0x11);
    out.push(0x9B00_8000 | (b << 16) | (a << 10) | (0x11 << 5) | dst);
}

/// Encode the W125 join pair: `Op::Phi` emits no machine instruction (the
/// definition is the register the edge moves write), `Op::PhiMove` is
/// `MOV Xd, Xm` (ORR Xd, XZR, Xm) into the φ's allocated register.
fn encode_aarch64_phi(
    inst: &Inst,
    alloc: &Alloc,
    out: &mut Vec<u32>,
) -> Result<Option<Reloc>, Error> {
    let Some(op) = inst.op_enum() else {
        return Err(Error::Integrity);
    };
    if op == Op::Phi {
        return Ok(None);
    }
    let target = u32::try_from(inst.imm).map_err(|_| Error::Integrity)?;
    let rd = aarch64_reg(
        alloc
            .reg_of(target)
            .expect("verify() proved every used handle is allocated"),
    );
    let rm = aarch64_reg(
        alloc
            .reg_of(inst.a)
            .expect("verify() proved every used handle is allocated"),
    );
    out.push(0xAA00_03E0 | (rm << 16) | rd);
    Ok(None)
}

/// The W81 bitwise NOT: `MVN Xd, Xm` — the ORN alias with XZR as the
/// first source (the LLVM-pinned `mvn x0, x0` = 0xAA2003E0), byte-pinned
/// only and not-run on this x86-64 host (the W54/W56 lane convention).
fn encode_aarch64_not(out: &mut Vec<u32>, a: u32, dst: u32) -> Option<Reloc> {
    out.push(0xAA20_0000 | (a << 16) | (31 << 5) | dst);
    None
}

/// Encode one instruction into the `AArch64` word buffer at `offset`.
/// Returns the relocation a call site contributes.
fn encode_aarch64_inst(
    inst: &Inst,
    alloc: &Alloc,
    offset: u64,
    block_starts: &BTreeMap<u32, u64>,
    out: &mut Vec<u32>,
) -> Result<Option<Reloc>, Error> {
    let Some(op) = inst.op_enum() else {
        // verify() rejects unknown discriminants before encode runs.
        return Err(Error::Integrity);
    };
    // verify() proved every used handle is defined, and the allocator bound
    // every defined handle — a miss here is an invariant break, never a
    // silent register 0 in the machine code (§3.6 invariant 5).
    let reg = |handle: u32| aarch64_reg(alloc.reg_of(handle).expect("allocated handle"));
    match op {
        Op::Nop => {
            out.push(0xD503_201F);
            Ok(None)
        }
        Op::Const => {
            let rd = reg(inst.dst);
            out.push(0xD280_0000 | (u32::try_from(inst.imm & 0xFFFF).unwrap_or(0) << 5) | rd);
            for half in 1..4_u64 {
                let half_word = (inst.imm >> (16 * half)) & 0xFFFF;
                if half_word != 0 {
                    out.push(
                        0xF280_0000
                            | (u32::try_from(half).unwrap_or(0) << 21)
                            | (u32::try_from(half_word).unwrap_or(0) << 5)
                            | rd,
                    );
                }
            }
            Ok(None)
        }
        Op::Add => {
            out.push(0x8B00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | reg(inst.dst));
            Ok(None)
        }
        Op::Sub => {
            out.push(0xCB00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | reg(inst.dst));
            Ok(None)
        }
        Op::Mul => {
            out.push(0x9B00_7C00 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | reg(inst.dst));
            Ok(None)
        }
        // The W54 trio's AArch64 pins: AND = 0x8A (opc 100010 N=0), ORR =
        // 0xAA (opc 101010), EOR = 0xCA (opc 0100) — the W51 Xor arm had
        // carried the AND base word (0x8A); the byte rode latent because
        // the arm lane is feature-gated not-run on the x86-64 hosts (W18's
        // standing lane).
        Op::Xor => {
            out.push(0xCA00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | reg(inst.dst));
            Ok(None)
        }
        Op::And => {
            out.push(0x8A00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | reg(inst.dst));
            Ok(None)
        }
        Op::Or => {
            out.push(0xAA00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | reg(inst.dst));
            Ok(None)
        }
        Op::Not => Ok(encode_aarch64_not(out, reg(inst.a), reg(inst.dst))),
        Op::Phi | Op::PhiMove => encode_aarch64_phi(inst, alloc, out),
        // The W56 variable shifts: LSLV/LSRV — the count rides the
        // operand register itself (the LLVM-pinned words, helper-held).
        Op::Shl | Op::Shr | Op::Sar => {
            encode_aarch64_shift(out, reg(inst.a), reg(inst.b), reg(inst.dst), op);
            Ok(None)
        }
        // The W57 division pins: SDIV Xd, Xn, Xm (0x9AC0_0C00 — the
        // LLVM-pinned signed-division word) for the quotient; the
        // remainder is the MSUB fold `a - (a / b) * b`, the quotient
        // riding the intra-procedure scratch x17 (the MulOv shape) and
        // MSUB Xd, Xn, Xm, Xa (0x9B00_8000) computing `dst = a - b * q`.
        // Byte-pinned only — execution on this ISA stays the standing
        // not-run set on the x86-64 hosts.
        // The W57 division pins — byte-pinned only, not-run on
        // execution on the x86-64 hosts (the helper holds the words).
        Op::Div | Op::Rem => {
            encode_aarch64_div(out, reg(inst.a), reg(inst.b), reg(inst.dst), op == Op::Rem);
            Ok(None)
        }
        // The W51 flag ops: the discarded-result `ADDS XZR, a, b` (or
        // `SUBS`, the CMP form) still sets the V flag, and the CSET folds
        // it into the flag word.
        Op::AddOv => {
            out.push(0xAB00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | 31);
            out.push(cset_vs(reg(inst.dst)));
            Ok(None)
        }
        Op::SubOv => {
            out.push(0xEB00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | 31);
            out.push(cset_vs(reg(inst.dst)));
            Ok(None)
        }
        // The 64-bit product overflows iff the high half (`SMULH`) is not
        // the sign-extension of the low half: MUL into dst, SMULH into the
        // intra-procedure scratch x17, SUBS xzr against `dst ASR #63` (the
        // comparison is equal when no overflow occurred), and the CSET
        // reads the Z the comparison sets — CSET NE = CSINC ..., EQ.
        Op::MulOv => {
            out.push(0x9B00_7C00 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | reg(inst.dst));
            out.push(0x9B40_7C00 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | 0x11);
            out.push(
                0xEB00_0000 | (0b10 << 22) | (reg(inst.dst) << 16) | (63 << 10) | (17 << 5) | 31,
            );
            out.push(cset_ne(reg(inst.dst)));
            Ok(None)
        }
        Op::CmpLt | Op::CmpEq | Op::CmpNe | Op::CmpLe | Op::CmpGt | Op::CmpGe => {
            let inv_cond = aarch64_cmp_cond(op).ok_or(Error::Integrity)?;
            encode_aarch64_cmp(out, reg(inst.a), reg(inst.b), reg(inst.dst), inv_cond);
            Ok(None)
        }
        Op::Load => {
            out.push(0xF940_0000 | (reg(inst.a) << 5) | reg(inst.dst));
            Ok(None)
        }
        Op::Store => {
            out.push(0xF900_0000 | (reg(inst.a) << 5) | reg(inst.b));
            Ok(None)
        }
        // The guard, the call, and the terminators share the block map and
        // the branch-range checks; they encode in one place.
        Op::Check | Op::Call | Op::Br | Op::Bz | Op::Ret | Op::RodataRef | Op::PanicCall => {
            encode_aarch64_control(inst, alloc, offset, block_starts, out)
        }
    }
}

/// `CSET Xd, VS` — `CSINC Xd, XZR, XZR, VC`: the machine overflow flag
/// folded into a 0/1 word (the same CSET form the `CmpLt` encoding rides,
/// with the inverted condition VC for the VS read).
const fn cset_vs(rd: u32) -> u32 {
    0x9A80_0000 | (31 << 16) | (7 << 12) | (1 << 10) | (31 << 5) | rd
}

/// `CSET Xd, NE` — `CSINC Xd, XZR, XZR, EQ`: the comparison-equal flag
/// inverted into a 0/1 word (the `MulOv` overflow read).
const fn cset_ne(rd: u32) -> u32 {
    0x9A80_0000 | (31 << 16) | (1 << 10) | (31 << 5) | rd
}

/// Encode the `AArch64` guard, call, and terminator ops — everything that
/// touches the branch encoders or the §2.5.3 GOT-trampoline span.
fn encode_aarch64_control(
    inst: &Inst,
    alloc: &Alloc,
    offset: u64,
    block_starts: &BTreeMap<u32, u64>,
    out: &mut Vec<u32>,
) -> Result<Option<Reloc>, Error> {
    let Some(op) = inst.op_enum() else {
        return Err(Error::Integrity);
    };
    // verify() proved every used handle is defined, and the allocator bound
    // every defined handle — a miss here is an invariant break, never a
    // silent register 0 in the machine code (§3.6 invariant 5).
    let reg = |handle: u32| -> u32 {
        aarch64_reg(
            alloc
                .reg_of(handle)
                .expect("verify() proved every used handle is allocated"),
        )
    };
    let target_block = |inst: &Inst| -> Result<u64, Error> {
        let target = u32::try_from(inst.imm).map_err(|_| Error::Layout)?;
        block_starts.get(&target).copied().ok_or(Error::Layout)
    };
    match op {
        Op::Check => {
            out.push(0xEB00_0000 | (reg(inst.b) << 16) | (reg(inst.a) << 5) | 31);
            out.push(0x5400_0000 | (2 << 5) | 0xB); // B.LT over the trap
            out.push(0xD420_0000); // BRK #0
            Ok(None)
        }
        Op::Call => {
            // Mini-ABI: args move into x0/x1, the §2.5.3 trampoline span is
            // reserved as three nops, the result moves out of x0.
            //
            // The allocatable set is x2–x9, all caller-saved under AAPCS64:
            // a forged callee is free to clobber them, so a caller value
            // held across the call must be preserved here (the AArch64
            // twin of the W55 x86-64 r8–r11 fix). x30 is caller-saved too,
            // and a forged body has no frame of its own to spill it: the
            // trampoline is that frame, so the link register rides the same
            // save set. Without it a NON-LEAF forged body (the chained
            // mix) loses its return address at its first call and its
            // final `ret x30` re-enters the last trampoline. Five `stp`
            // pairs push 80 bytes (sp stays 16-aligned), the call runs,
            // five `ldp` pairs pop them in reverse, and only then does the
            // result move (dst may be one of the restored registers, and
            // the call redefines it).
            out.push(0xA9BF_7BFD); // stp x29, x30, [sp, #-16]!
            out.push(0xA9BF_0FE2); // stp x2, x3, [sp, #-16]!
            out.push(0xA9BF_17E4); // stp x4, x5, [sp, #-16]!
            out.push(0xA9BF_1FE6); // stp x6, x7, [sp, #-16]!
            out.push(0xA9BF_27E8); // stp x8, x9, [sp, #-16]!
            out.push(0xAA00_0000 | (reg(inst.a) << 16) | (31 << 5));
            out.push(0xAA00_0000 | (reg(inst.b) << 16) | (31 << 5) | 1);
            let span = u32::try_from(offset).map_err(|_| Error::Overflow)? + 28;
            out.push(0xD503_201F);
            out.push(0xD503_201F);
            out.push(0xD503_201F);
            out.push(0xA8C1_27E8); // ldp x8, x9, [sp], #16
            out.push(0xA8C1_1FE6); // ldp x6, x7, [sp], #16
            out.push(0xA8C1_17E4); // ldp x4, x5, [sp], #16
            out.push(0xA8C1_0FE2); // ldp x2, x3, [sp], #16
            out.push(0xA8C1_7BFD); // ldp x29, x30, [sp], #16
            out.push(0xAA00_0000 | (31 << 5) | reg(inst.dst));
            Ok(Some(Reloc::new(span, RelocKind::AdrpLdrGot, inst.imm)))
        }
        Op::Br => {
            let target = target_block(inst)?;
            // imm26 spans ±32 MiB of words; a body that big is a bug.
            let words = word_distance(offset, target) / 4;
            if words.abs() >= (1 << 25) {
                return Err(Error::Layout);
            }
            out.push(crate::ingot::aarch64::b(offset, target));
            Ok(None)
        }
        Op::Bz => {
            let target = target_block(inst)?;
            // imm19 spans ±1 MiB of words.
            let words = word_distance(offset, target) / 4;
            if words.abs() >= (1 << 18) {
                return Err(Error::Layout);
            }
            let field = i32::try_from(words).map_or(u32::MAX, i32::cast_unsigned) & 0x7_FFFF;
            out.push(0xB400_0000 | (field << 5) | reg(inst.a));
            Ok(None)
        }
        Op::Ret => {
            let ra = reg(inst.a);
            if ra != 0 {
                out.push(0xAA00_0000 | (ra << 16) | (31 << 5));
            }
            out.push(0xD65F_03C0); // RET x30
            Ok(None)
        }
        Op::RodataRef => {
            // ADRP x8 + ADD x8, low12 — the pointer the RodataPtr relocation
            // patches — then the move into dst (x8 is the patcher's fixed
            // pair register, never allocatable).
            let dst = aarch64_reg(
                alloc
                    .reg_of(inst.dst)
                    .expect("verify() proved every used handle is allocated"),
            );
            out.push(crate::ingot::aarch64::adrp(8, offset, 0));
            out.push(crate::ingot::aarch64::add(8, 8, 0));
            out.push(0xAA00_0000 | (8 << 16) | (31 << 5) | dst); // mov dst, x8
            let site = u32::try_from(offset).map_err(|_| Error::Overflow)?;
            Ok(Some(Reloc::new(site, RelocKind::RodataPtr, inst.imm)))
        }
        Op::PanicCall => {
            // The W53 diverging call to the stock panic body: x29/x30 first,
            // the message pointer into x0, the message length into x1
            // (MOVZ+MOVK, one fixed two-word form for the plan's message
            // lengths), the Location pointer into x2, then the §2.5.3
            // trampoline span the GotIndirectCall relocation resolves
            // through the foreign symbol's GOT entry. No result move and no
            // restore pair — the call never returns. The pushed pair is the
            // frame the registered CFI reads at the call's return address:
            // the `blr` overwrites x30, so the caller's link register must
            // sit in a stack slot for the unwind through this body.
            out.push(0xA9BF_7BFD); // stp x29, x30, [sp, #-16]!
            out.push(0xAA00_0000 | (reg(inst.a) << 16) | (31 << 5)); // mov x0, msg
            let len = u32::try_from(inst.imm).unwrap_or(u32::MAX);
            out.push(0xD280_0000 | ((len & 0xFFFF) << 5) | 1); // movz x1, len
            out.push(0xF2A0_0000 | ((len >> 16) << 5) | 1); // movk x1, len>>16
            out.push(0xAA00_0000 | (reg(inst.b) << 16) | (31 << 5) | 2); // mov x2, loc
            let span = u32::try_from(offset).map_err(|_| Error::Overflow)? + 20;
            out.push(0xD503_201F);
            out.push(0xD503_201F);
            out.push(0xD503_201F);
            Ok(Some(Reloc::new(
                span,
                RelocKind::GotIndirectCall,
                panic_extern_symbol(),
            )))
        }
        _ => Err(Error::Integrity),
    }
}

/// Encode one instruction into the x86-64 byte buffer at `offset`. Returns
/// the relocation a call site contributes.
/// `dst = a <op> b` for the two-operand one-byte forms (`ADD`/`SUB`/`XOR`):
/// move `a` into the destination first, then apply the op against `b` — the
/// fresh-dst discipline the W51 differential control pinned.
fn encode_x86_64_move_op(out: &mut Vec<u8>, dst: u8, a: u8, b: u8, opcode: u8) {
    out.push(rex(true, a >= 8, dst >= 8));
    out.push(0x89); // MOV r/m64, r64
    out.push(mod_rm(a, dst));
    out.push(rex(true, b >= 8, dst >= 8));
    out.push(opcode);
    out.push(mod_rm(b, dst));
}

/// Fold the machine's overflow flag into `dst` as a 0/1 word: SETO writes
/// the flag into dst's low byte (the op result still sits in the upper
/// bytes), and the MOVZX materializes that byte as the whole word — the
/// same register, no scratch clobber.
fn encode_x86_64_flag_word(out: &mut Vec<u8>, dst: u8) {
    out.push(rex(true, false, dst >= 8));
    out.push(0x0F);
    out.push(0x90); // SETO r/m8
    out.push(mod_rm(0, dst));
    out.push(rex(true, dst >= 8, dst >= 8));
    out.push(0x0F);
    out.push(0xB6); // MOVZX r64, r/m8
    out.push(mod_rm(dst, dst));
}

/// The shared IMUL prefix (`dst = a * b`): the fresh-dst move of `a`
/// into dst, then the two-operand `IMUL dst, b` — the unchecked Mul's
/// whole encoding and the `MulOv` flag op's prefix (the full product sets
/// OF).
fn encode_x86_64_mul(out: &mut Vec<u8>, dst: u8, a: u8, b: u8) {
    out.push(rex(true, a >= 8, dst >= 8));
    out.push(0x89); // MOV r/m64, r64
    out.push(mod_rm(a, dst));
    out.push(rex(true, dst >= 8, b >= 8));
    out.push(0x0F);
    out.push(0xAF); // IMUL r64, r/m64
    out.push(mod_rm(dst, b));
}

/// Encode the W56 variable shift (`dst = a <<|>> b`) — the fresh-dst move/// of `a` into dst, the count of `b` into CL (the x86-64 variable shift
/// reads its count only from CL — rcx is register 1, never allocatable in
/// this mini-ABI), then the shift `D3 /4` (SHL) or `D3 /5` (SHR) applies
/// it to dst.
fn encode_x86_64_shift(out: &mut Vec<u8>, dst: u8, a: u8, b: u8, op: Op) {
    // mov dst, a — REX.W 89 /r (the fresh-dst discipline).
    out.push(rex(true, a >= 8, dst >= 8));
    out.push(0x89);
    out.push(mod_rm(a, dst));
    // mov rcx, b — the count lands in CL.
    out.push(rex(true, b >= 8, false));
    out.push(0x89);
    out.push(mod_rm(b, 1));
    // SHL/SHR/SAR r/m64, CL — REX.W D3 /4 (SHL), /5 (SHR), /7 (SAR).
    out.push(rex(true, false, dst >= 8));
    out.push(0xD3);
    out.push(mod_rm(
        match op {
            Op::Shl => 4,
            Op::Shr => 5,
            _ => 7,
        },
        dst,
    ));
}

/// Encode the W57 fixed-register division (`dst = a /|%' b`) — IDIV is
/// fixed-register on x86-64: the dividend marshals into RAX (CQO
/// sign-extends it into RDX:RAX), the divisor into RCX (register 1,
/// never allocatable — the shift count's scratch, so no allocatable value
/// crosses the op), and the quotient (RAX, [`Op::Div`]) or the remainder
/// (RDX, [`Op::Rem`]) moves into the destination. The op clobbers only
/// rax/rcx/rdx — the registers the allocator never binds — so the r8–r11
/// held-value contract the W55 trampoline protects stays intact, and the
/// fresh-dst discipline holds: dst is written last, from the fixed
/// result register.
fn encode_x86_64_div(out: &mut Vec<u8>, dst: u8, a: u8, b: u8, remainder: bool) {
    // mov rax, a — the dividend rides the fixed RAX (register 0).
    out.push(rex(true, a >= 8, false));
    out.push(0x89);
    out.push(mod_rm(a, 0));
    // mov rcx, b — the divisor rides RCX (register 1).
    out.push(rex(true, b >= 8, false));
    out.push(0x89);
    out.push(mod_rm(b, 1));
    // cqo — RAX sign-extends into RDX:RAX (the IDIV dividend form).
    out.push(rex(true, false, false));
    out.push(0x99);
    // idiv rcx — quotient in RAX, remainder in RDX.
    out.push(rex(true, false, false));
    out.push(0xF7);
    out.push(mod_rm(7, 1)); // /7 = IDIV
    // mov dst, rax|rdx — the quotient (Div) or the remainder (Rem).
    let result = if remainder { 2 } else { 0 };
    out.push(rex(true, false, dst >= 8));
    out.push(0x89);
    out.push(mod_rm(result, dst));
}

/// Encode the W125 join pair on x86-64: `Op::Phi` emits no bytes,
/// `Op::PhiMove` is `MOV r64, r64` into the φ's allocated register.
fn encode_x86_64_phi(
    inst: &Inst,
    alloc: &Alloc,
    out: &mut Vec<u8>,
) -> Result<Option<Reloc>, Error> {
    let Some(op) = inst.op_enum() else {
        return Err(Error::Integrity);
    };
    if op == Op::Phi {
        return Ok(None);
    }
    let target = u32::try_from(inst.imm).map_err(|_| Error::Integrity)?;
    let dst = X86_REGS[usize::try_from(
        alloc
            .reg_of(target)
            .expect("verify() proved every used handle is allocated"),
    )
    .unwrap_or(0)];
    let src = X86_REGS[usize::try_from(
        alloc
            .reg_of(inst.a)
            .expect("verify() proved every used handle is allocated"),
    )
    .unwrap_or(0)];
    out.push(rex(true, src >= 8, dst >= 8));
    out.push(0x89);
    out.push(mod_rm(src, dst));
    Ok(None)
}

/// Encode the W81 bitwise NOT (`dst = !a`): the fresh-dst move of `a`
/// into dst, then the one-operand `NOT r/m64` (REX.W F7 /2) — six bytes,
/// no scratch clobber.
fn encode_x86_64_not(out: &mut Vec<u8>, dst: u8, a: u8) {
    out.push(rex(true, a >= 8, dst >= 8));
    out.push(0x89); // MOV r/m64, r64
    out.push(mod_rm(a, dst));
    out.push(rex(true, false, dst >= 8));
    out.push(0xF7);
    out.push(mod_rm(2, dst)); // /2 = NOT
}

/// The x86-64 `SETcc` low-byte opcode for each comparison op: signed
/// SETL/SETE/SETNE/SETLE/SETG/SETGE over the CMP a - b flags.
const fn x86_64_setcc(op: Op) -> Option<u8> {
    match op {
        Op::CmpLt => Some(0x9C),
        Op::CmpEq => Some(0x94),
        Op::CmpNe => Some(0x95),
        Op::CmpLe => Some(0x9E),
        Op::CmpGt => Some(0x9F),
        Op::CmpGe => Some(0x9D),
        _ => None,
    }
}

fn encode_x86_64_inst(
    inst: &Inst,
    alloc: &Alloc,
    offset: u64,
    block_starts: &BTreeMap<u32, u64>,
    out: &mut Vec<u8>,
) -> Result<Option<Reloc>, Error> {
    let Some(op) = inst.op_enum() else {
        // verify() rejects unknown discriminants before encode runs.
        return Err(Error::Integrity);
    };
    // verify() proved every used handle is defined, and the allocator bound
    // every defined handle — a miss here is an invariant break, never a
    // silent register 0 in the machine code (§3.6 invariant 5).
    let reg = |handle: u32| -> u8 {
        let index = alloc
            .reg_of(handle)
            .expect("verify() proved every used handle is allocated");
        X86_REGS[usize::try_from(index).unwrap_or(0)]
    };
    match op {
        Op::Nop => {
            out.push(0x90);
            Ok(None)
        }
        Op::Phi | Op::PhiMove => encode_x86_64_phi(inst, alloc, out),
        Op::Const => {
            // MOV r64, imm64: REX.W(B) B8+robc imm64 — one fixed 10-byte
            // form, so the encoding never depends on the value's width.
            let dst = reg(inst.dst);
            out.push(rex(true, false, dst >= 8));
            out.push(0xB8 | (dst & 0x7));
            out.extend_from_slice(&inst.imm.to_le_bytes());
            Ok(None)
        }
        Op::Add | Op::Sub | Op::Xor | Op::And | Op::Or => {
            // Two-operand ISA: move `a` into the destination first, then
            // apply the op against `b` (the fresh-dst defect the W51
            // differential control caught — `ADD dst, b` alone computed
            // garbage + b whenever the destination was not already `a`).
            let (dst, a, b) = (reg(inst.dst), reg(inst.a), reg(inst.b));
            let opcode = match op {
                Op::Add => 0x01, // ADD r/m64, r64
                Op::Sub => 0x29, // SUB r/m64, r64
                Op::And => 0x21, // AND r/m64, r64
                Op::Or => 0x09,  // OR r/m64, r64
                _ => 0x31,       // XOR r/m64, r64
            };
            encode_x86_64_move_op(out, dst, a, b, opcode);
            Ok(None)
        }
        // The W56 variable shifts: the fresh-dst move, the count into CL,
        // and the shift — one helper, the arm stays a dispatch.
        Op::Shl | Op::Shr | Op::Sar => {
            let (dst, a, b) = (reg(inst.dst), reg(inst.a), reg(inst.b));
            encode_x86_64_shift(out, dst, a, b, op);
            Ok(None)
        }
        // The W81 bitwise NOT: the fresh-dst move of `a` into dst, then
        // the one-operand NOT.
        Op::Not => {
            let (dst, a) = (reg(inst.dst), reg(inst.a));
            encode_x86_64_not(out, dst, a);
            Ok(None)
        }
        // The W57 fixed-register division: one helper marshals the
        // dividend into RAX, the divisor into RCX, CQO-extends, IDIVs,
        // and moves the quotient (RAX) or the remainder (RDX) out.
        Op::Div | Op::Rem => {
            let (dst, a, b) = (reg(inst.dst), reg(inst.a), reg(inst.b));
            encode_x86_64_div(out, dst, a, b, op == Op::Rem);
            Ok(None)
        }
        // The W51 flag ops: the op runs into dst (whose wrapping word the
        // checked tuple's `.0` names), then SETO folds the machine's OF
        // into dst's low byte and the MOVZX materializes the 0/1 flag word
        // — every instruction inside dst, no scratch clobber.
        Op::AddOv | Op::SubOv | Op::MulOv => {
            let (dst, a, b) = (reg(inst.dst), reg(inst.a), reg(inst.b));
            if op == Op::MulOv {
                // IMUL r64, r/m64 (sets OF on the full product) — the
                // same move+IMUL prefix the unchecked Mul rides.
                encode_x86_64_mul(out, dst, a, b);
            } else {
                let opcode = if op == Op::AddOv { 0x01 } else { 0x29 };
                encode_x86_64_move_op(out, dst, a, b, opcode);
            }
            encode_x86_64_flag_word(out, dst);
            Ok(None)
        }
        Op::Mul => {
            // IMUL is two-operand (`dst = dst * src`), so the SSA `dst = a
            // * b` moves `a` into `dst` before multiplying by `b` — the
            // destination register holds nothing meaningful yet.
            let (dst, a, b) = (reg(inst.dst), reg(inst.a), reg(inst.b));
            encode_x86_64_mul(out, dst, a, b);
            Ok(None)
        }
        Op::CmpLt | Op::CmpEq | Op::CmpNe | Op::CmpLe | Op::CmpGt | Op::CmpGe => {
            let dst = reg(inst.dst);
            let setcc = x86_64_setcc(op).ok_or(Error::Integrity)?;
            // Zero the destination, compare, SETcc the low byte.
            out.push(rex(true, false, dst >= 8));
            out.push(0xC7); // MOV r/m64, imm32 (sign-extended)
            out.push(mod_rm(0, dst));
            out.extend_from_slice(&0_u32.to_le_bytes());
            let (dst_cmp, src_cmp) = (reg(inst.a), reg(inst.b));
            out.push(rex(true, src_cmp >= 8, dst_cmp >= 8));
            out.push(0x39); // CMP r/m64(a), r64(b) — SETcc reads a ⋆ b (the
            // 0x3B the encoding used read b - a, inverting
            // the comparison; the W51 probe caught it)
            out.push(mod_rm(src_cmp, dst_cmp));
            out.push(rex(true, false, dst >= 8));
            out.push(0x0F);
            out.push(setcc);
            out.push(mod_rm(0, dst));
            Ok(None)
        }
        Op::Load => {
            let (dst, addr) = (reg(inst.dst), reg(inst.a));
            out.push(rex(true, dst >= 8, addr >= 8));
            out.push(0x8B); // MOV r64, r/m64
            out.push(mod_rm(dst, addr));
            Ok(None)
        }
        Op::Store => {
            let (addr, val) = (reg(inst.a), reg(inst.b));
            out.push(rex(true, val >= 8, addr >= 8));
            out.push(0x89); // MOV r/m64, r64
            out.push(mod_rm(val, addr));
            Ok(None)
        }
        // The guard, the call, and the terminators share the branch
        // encoders and the §2.5.3 CALL span; they encode in one place.
        Op::Check | Op::Call | Op::Br | Op::Bz | Op::Ret | Op::RodataRef | Op::PanicCall => {
            encode_x86_64_control(inst, alloc, offset, block_starts, out)
        }
    }
}

/// The W53/W55 call trampoline: the alignment push keeps the call site
/// 16-byte aligned (the prologue's four callee-saved pushes leave rsp at
/// entry-32, an odd multiple of 8), the args move into the `SysV` argument
/// registers rdi/rsi — the registers the callee's prologue moves out of —
/// the 6-byte span covers either the direct `CALL rel32` or the indirect
/// `CALL [RIP+disp32]` the image's patcher resolves, the result moves out
/// of rax, and the alignment pops. W55: the trampoline also SAVES AND
/// RESTORES r8–r11 — the allocatable registers `SysV` marks caller-saved
/// (the mini-ABI's old comment named only rax/rcx/rdx, and a forged
/// callee's own allocator uses of r8–r11 destroyed a caller value held
/// across the GOT call: the corpus mix's 283 718 vs 280 600 defect, the
/// chained checked-add reading a stale register after the second/third
/// call). With the prologue's four pushes and the five saves here, rsp
/// stays 16-byte aligned at the call (entry−32−40 ≡ 0 mod 16).
fn encode_x86_64_call(
    out: &mut Vec<u8>,
    a: u8,
    b: u8,
    dst: u8,
    offset: u64,
    imm: u64,
) -> Result<Reloc, Error> {
    // MOV r/m64, r64: REX.W 89 /r — src in the reg field, dst in rm (the
    // same form `encode_x86_64_control`'s local closure carries).
    let mov_rr = |out: &mut Vec<u8>, dst: u8, src: u8| {
        out.push(rex(true, src >= 8, dst >= 8));
        out.push(0x89);
        out.push(mod_rm(src, dst));
    };
    out.push(0x50); // push rax
    mov_rr(out, 7, a); // mov rdi, a
    mov_rr(out, 6, b); // mov rsi, b
    out.extend_from_slice(&[0x41, 0x50]); // push r8
    out.extend_from_slice(&[0x41, 0x51]); // push r9
    out.extend_from_slice(&[0x41, 0x52]); // push r10
    out.extend_from_slice(&[0x41, 0x53]); // push r11
    let span = u32::try_from(offset).map_err(|_| Error::Overflow)? + 15;
    out.extend_from_slice(&[0x90; 6]);
    out.extend_from_slice(&[0x41, 0x5B]); // pop r11
    out.extend_from_slice(&[0x41, 0x5A]); // pop r10
    out.extend_from_slice(&[0x41, 0x59]); // pop r9
    out.extend_from_slice(&[0x41, 0x58]); // pop r8
    mov_rr(out, dst, 0); // mov dst, rax
    out.push(0x58); // pop rax
    Ok(Reloc::new(span, RelocKind::RipRel, imm))
}

/// Encode the x86-64 guard, call, and terminator ops — everything that
/// touches the branch encoders or the §2.5.3 `CALL rel32` span.
fn encode_x86_64_control(
    inst: &Inst,
    alloc: &Alloc,
    offset: u64,
    block_starts: &BTreeMap<u32, u64>,
    out: &mut Vec<u8>,
) -> Result<Option<Reloc>, Error> {
    let Some(op) = inst.op_enum() else {
        return Err(Error::Integrity);
    };
    // verify() proved every used handle is defined, and the allocator bound
    // every defined handle — a miss here is an invariant break, never a
    // silent register 0 in the machine code (§3.6 invariant 5).
    let reg = |handle: u32| -> u8 {
        let index = alloc
            .reg_of(handle)
            .expect("verify() proved every used handle is allocated");
        X86_REGS[usize::try_from(index).unwrap_or(0)]
    };
    let mov_rr = |out: &mut Vec<u8>, dst: u8, src: u8| {
        // MOV r/m64, r64: REX.W 89 /r — src in the reg field, dst in rm.
        out.push(rex(true, src >= 8, dst >= 8));
        out.push(0x89);
        out.push(mod_rm(src, dst));
    };
    let target_block = |inst: &Inst| -> Result<u64, Error> {
        let target = u32::try_from(inst.imm).map_err(|_| Error::Layout)?;
        block_starts.get(&target).copied().ok_or(Error::Layout)
    };
    match op {
        Op::Check => {
            let (a, b) = (reg(inst.a), reg(inst.b));
            encode_x86_64_check(a, b, out);
            Ok(None)
        }
        Op::Call => {
            let reloc = encode_x86_64_call(
                out,
                reg(inst.a),
                reg(inst.b),
                reg(inst.dst),
                offset,
                inst.imm,
            )?;
            Ok(Some(reloc))
        }
        Op::Br => {
            let target = target_block(inst)?;
            let rel = word_distance(offset, target) - 5;
            let Ok(rel32) = i32::try_from(rel) else {
                return Err(Error::Layout);
            };
            out.push(0xE9); // JMP rel32
            out.extend_from_slice(&rel32.to_le_bytes());
            Ok(None)
        }
        Op::Bz => {
            let target = target_block(inst)?;
            let a = reg(inst.a);
            out.push(rex(true, a >= 8, a >= 8));
            out.push(0x85); // TEST a, a
            out.push(mod_rm(a, a));
            let rel = word_distance(offset, target) - 9;
            let Ok(rel32) = i32::try_from(rel) else {
                return Err(Error::Layout);
            };
            out.push(0x0F);
            out.push(0x84); // JE rel32
            out.extend_from_slice(&rel32.to_le_bytes());
            Ok(None)
        }
        Op::Ret => {
            let ra = reg(inst.a);
            if ra != 0 {
                mov_rr(out, 0, ra); // mov rax, a
            }
            // The SysV epilogue: restore the four callee-saved registers the
            // prologue pushed, in reverse order (r13, r12, rbp, rbx).
            out.push(0x41);
            out.push(0x5D); // pop r13
            out.push(0x41);
            out.push(0x5C); // pop r12
            out.push(0x5D); // pop rbp
            out.push(0x5B); // pop rbx
            out.push(0xC3); // RET
            Ok(None)
        }
        Op::RodataRef => {
            // LEA r64, [RIP+disp32] — the pointer the RodataPtr relocation
            // patches to the ingot's rodata base plus the named offset. The
            // disp32 sits at site+3 (REX + opcode + ModRM).
            let dst = reg(inst.dst);
            out.push(rex(true, dst >= 8, false));
            out.push(0x8D);
            out.push(((dst & 0x7) << 3) | 0x05); // mod=00, rm=101: RIP-relative
            out.extend_from_slice(&0_i32.to_le_bytes());
            let site = u32::try_from(offset).map_err(|_| Error::Overflow)?;
            Ok(Some(Reloc::new(site, RelocKind::RodataPtr, inst.imm)))
        }
        Op::PanicCall => {
            // The W53 diverging call to the stock panic body: the alignment
            // push, the message pointer into rdi, the message length into
            // rsi (movabs, one fixed form), the Location pointer into rdx,
            // then the 6-byte indirect-call span the GotIndirectCall
            // relocation resolves through the foreign symbol's GOT entry.
            // No result move, no pop — the call never returns.
            out.push(0x50); // push rax
            mov_rr(out, 7, reg(inst.a)); // mov rdi, msg
            out.push(rex(true, false, false));
            out.push(0xBE); // movabs rsi, imm64
            out.extend_from_slice(&inst.imm.to_le_bytes());
            mov_rr(out, 2, reg(inst.b)); // mov rdx, loc
            let span = u32::try_from(offset).map_err(|_| Error::Overflow)? + 17;
            out.extend_from_slice(&[0x90; 6]);
            Ok(Some(Reloc::new(
                span,
                RelocKind::GotIndirectCall,
                panic_extern_symbol(),
            )))
        }
        _ => Err(Error::Integrity),
    }
}

/// Emit one verified body through the selected tier's pipeline: isel,
/// regalloc, and the direct encoding into an [`Ingot`] keyed by the
/// §2.4.2 compile key at `tier` — the tier flag in the key is W13's
/// deliverable ("tier flag in `compile_key`"), so an ingot from one tier
/// is never served as another's. The pass pipeline itself is the caller's
/// (§2.4.3: the `-O2` tier runs [`crate::passes`] over the same SSA
/// first). No assembler, no textual round-trip: the machine encodings are
/// written straight into the code buffer, cross-function calls reserve
/// the §2.5.3 span and carry one relocation naming the callee symbol, and
/// the same inputs emit byte-identical bytes (§3.6 invariant 3).
///
/// # Errors
///
/// Returns [`Error::Ssa`] when the body fails SSA verification,
/// [`Error::Pressure`] when live values exceed [`REGISTERS`], and
/// [`Error::Layout`] when a branch offset does not fit its immediate field.
///
/// # Panics
///
/// Panics only on an allocator invariant break — a used handle the regalloc
/// never bound. [`verify`] proves every used handle is defined and the
/// allocator binds every defined handle, so the panic names a broken
/// invariant rather than letting the encoding serve a silent register 0
/// (§3.6 invariant 5).
pub fn emit(
    body: &Body,
    compile_id: &CompileId,
    tier: Tier,
    symbol: u64,
    target: Target,
    panic: Panic,
    producer: Producer,
) -> Result<Ingot, Error> {
    if !verify(body).is_empty() {
        return Err(Error::Ssa);
    }
    let alloc = regalloc(body);
    if !alloc.violations.is_empty() {
        return Err(Error::Pressure);
    }

    // Pre-pass: byte lengths place every block before the encoders run.
    let prologue_words = usize::try_from(body.arity()).unwrap_or(0).min(MAX_ARGS);
    let block_starts = layout_starts(body, target, prologue_words);

    // The header's key: the §2.4.2 compile key with the entry symbol
    // folded beside it (W55's record-key derivation) — the same fold the
    // emit walk stores under, so the header always vouches for the key
    // the record sits at (INV-01) even for two crates whose bodies
    // normalize identically (the §2.4.2 identity is content-only; the
    // emitted artifacts are not — each crate's own entry symbol and
    // panic-edge rodata).
    let key = ingot_record_key(
        compile_key(compile_id, tier, target, panic, producer),
        symbol,
    );
    let mut relocs = Vec::new();
    match target {
        Target::AppleSilicon | Target::LinuxArm64 => {
            let mut words = Vec::new();
            // Prologue: move each arriving arg out of its call-argument
            // register (x0/x1) into its allocated register. The plan's
            // AArch64 register set (x2-x9) is caller-saved, so the prologue
            // needs no callee-saved saves.
            for arg in 0..prologue_words {
                let arrival = u32::try_from(arg).unwrap_or(NO_VALUE);
                let assigned = aarch64_reg(
                    alloc
                        .reg_of(u32::try_from(arg).unwrap_or(NO_VALUE))
                        .unwrap_or(0),
                );
                // Arrival registers are x0/x1, never in the allocatable set,
                // so every argument moves once.
                words.push(0xAA00_0000 | (arrival << 16) | (31 << 5) | assigned);
            }
            let mut offset = u64::try_from(words.len()).unwrap_or(0) * 4;
            for inst in body.insts() {
                if let Some(reloc) =
                    encode_aarch64_inst(inst, &alloc, offset, &block_starts, &mut words)?
                {
                    relocs.push(reloc);
                }
                offset += u64::try_from(inst_bytes(inst, target)).unwrap_or(0);
            }
            let mut bytes = Vec::with_capacity(words.len() * 4);
            for word in &words {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            build_ingot(key, symbol, &bytes, relocs, body, target)
        }
        Target::LinuxX86_64 => {
            // W53: the SysV prologue (the four callee-saved pushes the
            // contract and the composed CFI both name, then the arg moves).
            let mut bytes = x86_64_prologue(prologue_words, &alloc);
            let mut offset = u64::try_from(bytes.len()).unwrap_or(0);
            for inst in body.insts() {
                if let Some(reloc) =
                    encode_x86_64_inst(inst, &alloc, offset, &block_starts, &mut bytes)?
                {
                    relocs.push(reloc);
                }
                offset += u64::try_from(inst_bytes(inst, target)).unwrap_or(0);
            }
            build_ingot(key, symbol, &bytes, relocs, body, target)
        }
    }
}

/// The per-block layout starts: the prologue's length, then every
/// instruction's byte length walks the blocks in order — the pre-pass the
/// encoders' branch-offset arithmetic reads.
#[must_use]
fn layout_starts(body: &Body, target: Target, prologue_words: usize) -> BTreeMap<u32, u64> {
    // The x86-64 prologue pushes the four callee-saved registers the plan's
    // register set allocates (SysV compliance — a stock caller's live
    // rbx/rbp/r12/r13 survive a forged call, and the unwinder's CFI names
    // the save slots), then moves the arriving arguments.
    let prologue_len = match target {
        Target::AppleSilicon | Target::LinuxArm64 => prologue_words * 4,
        Target::LinuxX86_64 => 6 + prologue_words * 3,
    };
    let mut block_starts: BTreeMap<u32, u64> = BTreeMap::new();
    let mut offset = u64::try_from(prologue_len).unwrap_or(0);
    for inst in body.insts() {
        block_starts.entry(inst.block).or_insert(offset);
        offset += u64::try_from(inst_bytes(inst, target)).unwrap_or(0);
    }
    block_starts
}

/// The x86-64 arriving-argument registers, in argument order.
const ARG_REGS: [u8; MAX_ARGS] = [7, 6]; // rdi, rsi

/// The `x86-64` overflow guard the `Check` op encodes: `CMP a, b` then the
/// conditional jump over the trap — continue when `a < b`, the `AArch64`
/// B.LT contract ("trap unless a < b"): the guard fires the UD2 on
/// `a >= b` (the W51 differential caught the pair: the old `0x3B`/JGE
/// encoding read `b - a` and continued on `a >= b` — the trap fired no
/// case, and a bounds check inverted).
fn encode_x86_64_check(a: u8, b: u8, out: &mut Vec<u8>) {
    out.push(rex(true, b >= 8, a >= 8));
    out.push(0x39); // CMP r/m64(a), r64(b) — the guard reads a - b
    out.push(mod_rm(b, a));
    out.push(0x0F);
    out.push(0x8C); // JL over the trap — continue when a < b
    out.extend_from_slice(&2_u32.to_le_bytes());
    out.push(0x0F);
    out.push(0x0B); // UD2
}

/// The `x86-64` `SysV` prologue the forged bodies open with: the four
/// callee-saved pushes (`rbx`, `rbp`, `r12`, `r13` — 6 bytes) the contract and the
/// composed CFI both name.
#[must_use]
fn x86_64_prologue(prologue_words: usize, alloc: &Alloc) -> Vec<u8> {
    let mut bytes = vec![
        0x53_u8, // push rbx
        0x55,    // push rbp
        0x41, 0x54, // push r12
        0x41, 0x55, // push r13
    ];
    for arg in 0..prologue_words {
        let arrival = ARG_REGS[arg];
        let assigned = X86_REGS[usize::try_from(
            alloc
                .reg_of(u32::try_from(arg).unwrap_or(NO_VALUE))
                .expect("the fixture allocates every argument slot"),
        )
        .unwrap_or(0)];
        // Arrival registers (rdi/rsi) are never in the allocatable set, so
        // every argument moves once.
        bytes.push(rex(true, arrival >= 8, assigned >= 8));
        bytes.push(0x89); // MOV r/m64, r64
        bytes.push(mod_rm(arrival, assigned));
    }
    bytes
}

/// The CFI chain the W53 unwinding rides, in the target's own dialect: the
/// x86-64 prologue-frame chain (below), or the `AArch64` chain whose CIE is
/// clang's `zR` shape (`pcrel|sdata8`) and whose FDE describes the trampoline
/// frames at the exact return addresses a panic can unwind from.
///
/// The frame address is a zero placeholder the executor patches at
/// registration time (it cannot ride CAS bytes under ASLR — the D-08
/// composer's own contract).
#[must_use]
fn compose_cfi_chain(body: &Body, code_len: u64, target: Target) -> Vec<u8> {
    match target {
        Target::LinuxX86_64 => {
            let prologue_bytes = 6 + 3 * usize::try_from(body.arity()).unwrap_or(0);
            let prologue_len = u8::try_from(prologue_bytes).unwrap_or(u8::MAX);
            compose_cfi_chain_x86_64(code_len, prologue_len)
        }
        Target::AppleSilicon | Target::LinuxArm64 => compose_cfi_chain_aarch64(body, code_len),
    }
}

/// The `AArch64` CFI chain: a version-1 CIE with the `zR` augmentation and
/// `DW_EH_PE_pcrel | DW_EH_PE_sdata4` FDE encoding (the dialect
/// `__register_frame` documents on macOS: "The FDE must use pc-rel
/// addressing"), the initial rule `CFA = sp + 0` (the forged body opens no
/// frame), and one FDE whose rules track the two trampoline shapes at the
/// pcs an unwind can name:
///
/// - a [`Op::Call`](crate::forge::Op::Call) pushes 80 bytes before its
///   `blr`; the return address (the trampoline's first restore) sees
///   `CFA = sp + 80` with x30 at `CFA - 8` and x29 at `CFA - 16`, and the
///   state returns to the entry frame once the restores complete;
/// - a [`Op::PanicCall`](crate::forge::Op::PanicCall) pushes 16 bytes and
///   never returns; its return address sees `CFA = sp + 16` with the same
///   two rules, and the next block restores the entry state.
#[must_use]
fn compose_cfi_chain_aarch64(body: &Body, code_len: u64) -> Vec<u8> {
    // One CFI event at a byte offset: enter a pushed trampoline frame
    // (the pushed byte count), or return to the entry frame.
    enum Event {
        Pushed(u32),
        Restored,
    }
    let prologue_words = usize::try_from(body.arity()).unwrap_or(0).min(MAX_ARGS);
    let block_starts = layout_starts(body, Target::LinuxArm64, prologue_words);
    let mut events: Vec<(u64, Event)> = Vec::new();
    let mut offset = u64::try_from(prologue_words).unwrap_or(0) * 4;
    for inst in body.insts() {
        match inst.op_enum() {
            Some(Op::Call) => {
                // The rules take effect at the call and describe its return
                // address (span + the 12-byte trampoline); the restore rules
                // take effect once the five pairs have popped.
                events.push((offset, Event::Pushed(80)));
                events.push((offset + 60, Event::Restored));
            }
            Some(Op::PanicCall) => {
                events.push((offset, Event::Pushed(16)));
                if let Some((_, &start)) = block_starts.range(inst.block.saturating_add(1)..).next()
                {
                    // One byte before the next block: the advance lands
                    // strictly before its pc, so the restore row applies
                    // there (a row at exactly the pc is never parsed).
                    events.push((start.saturating_sub(1), Event::Restored));
                }
            }
            _ => {}
        }
        offset += u64::try_from(inst_bytes(inst, Target::LinuxArm64)).unwrap_or(0);
    }
    events.sort_by_key(|(at, _)| *at);

    let cie = aarch64_cie();

    let mut cfi: Vec<u8> = Vec::new();
    let mut cursor = 0_u64;
    let advance = |out: &mut Vec<u8>, from: u64, to: u64| {
        let delta = to.saturating_sub(from);
        if delta == 0 {
            return;
        }
        if delta < 0x40 {
            out.push(0x40 | u8::try_from(delta).unwrap_or(0x3F));
        } else if delta <= 0xFF {
            out.push(0x02); // DW_CFA_advance_loc1
            out.push(u8::try_from(delta).unwrap_or(0xFF));
        } else if delta <= 0xFFFF {
            out.push(0x03); // DW_CFA_advance_loc2
            out.extend_from_slice(&u16::try_from(delta).unwrap_or(u16::MAX).to_le_bytes());
        } else {
            out.push(0x04); // DW_CFA_advance_loc4
            out.extend_from_slice(&u32::try_from(delta).unwrap_or(u32::MAX).to_le_bytes());
        }
    };
    for (at, event) in events {
        advance(&mut cfi, cursor, at);
        cursor = at;
        match event {
            Event::Pushed(bytes) => {
                // DW_CFA_def_cfa_offset, then the x30/x29 save slots.
                cfi.push(0x0E);
                cfi.push(u8::try_from(bytes).unwrap_or(0xFF));
                cfi.push(0x80 | 0x1E); // DW_CFA_offset x30
                cfi.push(1); // CFA - 8
                cfi.push(0x80 | 0x1D); // DW_CFA_offset x29
                cfi.push(2); // CFA - 16
            }
            Event::Restored => {
                cfi.push(0x0E); // DW_CFA_def_cfa_offset
                cfi.push(0);
                cfi.push(0x08); // DW_CFA_same_value x30
                cfi.push(30);
                cfi.push(0x08); // DW_CFA_same_value x29
                cfi.push(29);
            }
        }
    }
    while cfi.len() % 4 != 0 {
        cfi.push(0x00);
    }

    let fde_start = cie.len();
    let fde_content = u32::try_from(4 + 8 + 8 + 1 + cfi.len()).expect("the FDE head fits u32");
    let mut chain = cie;
    chain.extend_from_slice(&fde_content.to_le_bytes());
    // cie_ptr is the distance from its own field to the CIE start.
    chain.extend_from_slice(
        &u32::try_from(fde_start + 4)
            .expect("the CIE offset fits u32")
            .to_le_bytes(),
    );
    chain.extend_from_slice(&0_i64.to_le_bytes()); // pc_begin: pcrel placeholder
    chain.extend_from_slice(&code_len.to_le_bytes());
    chain.push(0); // FDE augmentation data length
    chain.extend_from_slice(&cfi);
    chain.extend_from_slice(&0_u32.to_le_bytes()); // the section terminator
    chain
}

/// The `AArch64` CIE: length, zero id, version 1, the `zR` augmentation,
/// code alignment 1, data alignment minus eight, return address x30, one
/// augmentation byte naming the FDE encoding (`pcrel|sdata8`), then the
/// initial rule `CFA = sp + 0`.
#[must_use]
fn aarch64_cie() -> Vec<u8> {
    let mut cie: Vec<u8> = vec![
        0, 0, 0, 0, // length placeholder
        0, 0, 0, 0,    // CIE id: zero distinguishes a CIE
        0x01, // version
        b'z', b'R', 0,    // augmentation: zR
        0x01, // code_alignment_factor
        0x78, // data_alignment_factor (sleb128 -8)
        0x1E, // return_address_register: x30
        0x01, // augmentation data length
        0x1C, // DW_EH_PE_pcrel | DW_EH_PE_sdata8
        0x0C, 0x1F, 0x00, // DW_CFA_def_cfa sp(31), 0
    ];
    while cie.len() % 4 != 0 {
        cie.push(0x00); // DW_CFA_nop padding
    }
    let content = u32::try_from(cie.len() - 4).expect("the CIE head fits u32");
    cie[0..4].copy_from_slice(&content.to_le_bytes());
    cie
}
/// The x86-64 CFI chain the W53 unwinding rides: one CIE whose initial
/// rule names the forged prologue's steady-state CFA (rsp + 48 — the four
/// callee-saved pushes plus the call sites' alignment push) and one FDE
/// whose rules place the prologue's save slots (`rbx`/`rbp`/`r12`/`r13`, then the
/// return address) after the prologue's length.
#[must_use]
fn compose_cfi_chain_x86_64(code_len: u64, prologue_len: u8) -> Vec<u8> {
    let mut cie: Vec<u8> = vec![
        0, 0, 0, 0, // length placeholder
        0, 0, 0, 0,    // CIE_id: zero distinguishes a CIE
        0x01, // version
        0x00, // augmentation: empty — absptr FDE encoding
        0x01, // code_alignment_factor
        0x78, // data_alignment_factor (sleb128 -8)
        0x10, // return_address_register
        0x0C, 0x07, 0x30, // DW_CFA_def_cfa rsp(7), 48
    ];
    while cie.len() != 16 {
        cie.push(0x00); // DW_CFA_nop padding; the FDE lands 8-aligned at 16
    }
    let content_len = u32::try_from(cie.len() - 4).expect("the CIE head fits u32");
    cie[0..4].copy_from_slice(&content_len.to_le_bytes());
    // The FDE's CFI: advance past the prologue, then the save-slot offsets
    // (each rule: DW_CFA_offset reg, uleb slot — slot steps of 8 down from
    // the CFA).
    let mut cfi: Vec<u8> = vec![0x40 | prologue_len]; // DW_CFA_advance_loc
    let rule = |out: &mut Vec<u8>, reg: u8, slot: u8| {
        out.push(0x80 | reg);
        out.push(slot);
    };
    rule(&mut cfi, 3, 2); // rbx at CFA-16
    rule(&mut cfi, 6, 3); // rbp at CFA-24
    rule(&mut cfi, 12, 4); // r12 at CFA-32
    rule(&mut cfi, 13, 5); // r13 at CFA-40
    rule(&mut cfi, 16, 1); // the return address at CFA-8
    while cfi.len() % 4 != 0 {
        cfi.push(0x00);
    }
    let fde_content_len = u32::try_from(4 + 8 + 8 + cfi.len()).expect("the FDE head fits u32");
    let mut chain = cie;
    chain.extend_from_slice(&fde_content_len.to_le_bytes());
    chain.extend_from_slice(&20_u32.to_le_bytes()); // the cie_ptr field's own offset
    chain.extend_from_slice(&0_u64.to_le_bytes()); // pc_begin: the executor's placeholder
    chain.extend_from_slice(&code_len.to_le_bytes());
    chain.extend_from_slice(&cfi);
    chain.extend_from_slice(&0_u32.to_le_bytes()); // the section terminator
    chain
}

/// Assemble the ingot record: header keyed by the compile identity, the
/// code bytes, the sorted relocation table (the W53 panic edge's
/// data-reloc pointers merge in), the body's rodata (the message +
/// Location constants), and — on the x86-64 lane — the CFI chain the
/// D-08 registration walks.
fn build_ingot(
    key: Key,
    symbol: u64,
    code: &[u8],
    mut relocs: Vec<Reloc>,
    body: &Body,
    target: Target,
) -> Result<Ingot, Error> {
    relocs.extend_from_slice(body.data_relocs());
    relocs.sort_by_key(|reloc| reloc.code_off);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(code);
    builder.rodata(body.rodata());
    // The unwind region: the target's own CFI chain (the x86-64 prologue
    // frame, or the AArch64 trampoline-frame rules the macOS `zR` dialect
    // registers).
    builder.unwind(&compose_cfi_chain(
        body,
        u64::try_from(code.len()).unwrap_or(0),
        target,
    ));
    for reloc in &relocs {
        builder.reloc(*reloc);
    }
    builder.finish()
}

/// The facts one driven `-O0` pipeline run reports: the verifier's and
/// allocator's verdict, the register pressure, the emitted code length,
/// the relocation count, and the record key the emitted ingot carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeReport {
    /// Every violation, in detection order. An honest run is empty.
    pub violations: Vec<ForgeViolation>,
    /// The peak number of simultaneously-live values.
    pub pressure: usize,
    /// The emitted code length in bytes (0 when a violation stopped the
    /// pipeline before emit).
    pub code_len: usize,
    /// The relocation count — one per cross-function call (§2.5.1
    /// invariant 1: calls reach their target through the GOT).
    pub relocs: usize,
    /// The §2.4.2 compile key the emitted ingot is stored under.
    pub key: Key,
}

/// Drive the `-O0` pipeline over `body` for `target`, holding it to §3.6
/// invariant 3 (determinism — the encoders are pure functions of the body
/// and its key inputs) and §3.7's planted-bug discipline. The report's
/// facts are what a §4.1-style budget table reads.
#[must_use]
pub fn drive_forge(body: &Body, target: Target) -> ForgeReport {
    drive_forge_lever(body, target, false)
}

/// [`drive_forge`] with the §3.7 lever: `ignore_liveness` swaps the
/// linear-scan allocator for a round-robin one that hands out registers by
/// definition order — the planted bug the liveness-overlap check exists to
/// catch.
#[must_use]
pub fn drive_forge_lever(body: &Body, target: Target, ignore_liveness: bool) -> ForgeReport {
    let mut violations = verify(body);
    let compile_id =
        CompileId::from_bytes(*Key::of(bytemuck::cast_slice::<Inst, u8>(body.insts())).as_bytes());
    let key = compile_key(
        &compile_id,
        Tier::Dev,
        target,
        Panic::Unwind,
        Producer::new(1),
    );
    let mut code_len = 0;
    let mut relocs = 0;

    let alloc = if ignore_liveness {
        // The planted allocator: register r = handle % REGISTERS, def order
        // by handle number (push order is def order). Pressure stays the
        // honest scan's; the overlap check below is what must fire.
        let honest = regalloc(body);
        let modulo = u32::try_from(REGISTERS).unwrap_or(u32::MAX);
        let assigns: BTreeMap<u32, u32> = (0..body.values())
            .map(|handle| (handle, handle % modulo))
            .collect();
        let ranges = live_ranges(body);
        let overlaps = overlap_violations(&ranges, &assigns);
        let mut lever = Alloc {
            assigns,
            pressure: honest.pressure(),
            violations: overlaps,
        };
        lever.violations.extend(honest.violations);
        lever
    } else {
        regalloc(body)
    };
    let pressure = alloc.pressure();
    violations.extend(alloc.violations.iter().copied());

    if violations.is_empty() {
        let Ok(ingot) = emit(
            body,
            &compile_id,
            Tier::Dev,
            CALLED_SYMBOL,
            target,
            Panic::Unwind,
            Producer::new(1),
        ) else {
            // The pipeline emitted nothing only when a violation already
            // stopped it; the empty report is the honest observation.
            return ForgeReport {
                violations,
                pressure,
                code_len,
                relocs,
                key,
            };
        };
        code_len = ingot.code().len();
        relocs = ingot.relocs().len();
    }

    ForgeReport {
        violations,
        pressure,
        code_len,
        relocs,
        key,
    }
}

/// The §2.4.3 fixture: a body with two arriving arguments, an
/// arithmetic prologue, a compare and a bounds-style guard, a zero-branch
/// into a second path, a load, a multiply, a GOT-indirect call (§2.5.1
/// invariant 1), and returns on both paths — 14 instructions over three
/// blocks, everything the `-O0` isel selects for. The honest run verifies
/// clean, allocates within [`REGISTERS`], and emits one relocation.
#[must_use]
pub fn forge_schedule() -> Body {
    let mut body = Body::new(2);
    // Block 0: guard the arguments, then branch on the comparison.
    let one = body.push(Inst::const_(0, 1));
    let limit = body.push(Inst::const_(0, 32));
    let sum = body.push(Inst::add(0, 0, limit)); // sum = arg0 + 32
    let low = body.push(Inst::cmp_lt(0, sum, one));
    body.push(Inst::check(0, sum, limit));
    body.push(Inst::bz(0, low, 2));
    // Block 1: the fall-through path loads, multiplies, calls, stores.
    let value = body.push(Inst::load(1, 1)); // *arg1
    let product = body.push(Inst::mul(1, sum, value));
    let called = body.push(Inst::call(1, CALLED_SYMBOL, sum, value));
    let mixed = body.push(Inst::add(1, product, called));
    body.push(Inst::store(1, 1, mixed));
    body.push(Inst::ret(1, mixed));
    // Block 2: the branch target returns zero.
    let zero = body.push(Inst::const_(2, 0));
    body.push(Inst::ret(2, zero));
    body
}

/// The planted-bug control for SSA reads: an arithmetic operand names a
/// handle defined two instructions later. A correct verifier reports
/// [`ForgeViolation::ReadBeforeDef`].
#[must_use]
pub fn planted_read_before_def() -> Vec<ForgeViolation> {
    let mut body = Body::new(0);
    let one = body.push(Inst::const_(0, 1));
    let _sum = body.push(Inst::add(0, one, one));
    body.push(Inst::const_(0, 2)); // defines handle 2, after the read
    body.push(Inst::ret(0, one));
    body.insts_mut()[1].b = 2;
    verify(&body)
}

/// The planted-bug control for SSA single assignment: a second constant
/// reuses an earlier handle. A correct verifier reports
/// [`ForgeViolation::DoubleAssign`].
#[must_use]
pub fn planted_double_assign() -> Vec<ForgeViolation> {
    let mut body = Body::new(0);
    body.push(Inst::const_(0, 1));
    body.push(Inst::const_(0, 2));
    body.push(Inst::ret(0, 0));
    body.insts_mut()[1].dst = 0;
    verify(&body)
}

/// The planted-bug control for dangling handles: a return reads a handle
/// nothing defines. A correct verifier reports
/// [`ForgeViolation::DanglingHandle`].
#[must_use]
pub fn planted_dangling_handle() -> Vec<ForgeViolation> {
    let mut body = Body::new(0);
    let one = body.push(Inst::const_(0, 1));
    body.push(Inst::ret(0, one));
    body.insts_mut()[1].a = 999;
    verify(&body)
}

/// The §3.7 planted-bug control for the register allocator: the same body
/// driven through the lever allocator, which ignores live ranges and hands
/// registers out round-robin. A correct oracle reports
/// [`ForgeViolation::RegisterOverwrite`]; the honest allocation on the
/// same body is clean.
#[must_use]
pub fn planted_register_overwrite() -> OverwritePlant {
    // One long-lived constant sits across a chain of short-lived values
    // and one later constant, so the round-robin allocator's ninth binding
    // (handle 8 → r0) lands on the still-live handle 0 while the honest
    // scan has long since freed its register — exactly one colliding
    // register, reported once.
    let mut body = Body::new(0);
    let long = body.push(Inst::const_(0, 1)); // h0, live to the end
    let short = body.push(Inst::const_(0, 2)); // h1, dead after the next
    let mut acc = body.push(Inst::add(0, short, short)); // h2
    for _ in 0..5 {
        acc = body.push(Inst::add(0, acc, acc)); // h3..h7, each dead at once
    }
    let _later = body.push(Inst::const_(0, 9)); // h8: the collision
    for _ in 0..4 {
        acc = body.push(Inst::add(0, acc, acc)); // h9..h12, partners dead
    }
    let fin = body.push(Inst::add(0, acc, long)); // h13 reads the live h0
    body.push(Inst::ret(0, fin));
    let violations = drive_forge_lever(&body, Target::LinuxArm64, true).violations;
    OverwritePlant { body, violations }
}

/// A planted register-overwrite run: the body the plant was built from and
/// the oracle's verdict on it.
#[derive(Clone, Debug)]
pub struct OverwritePlant {
    /// The body the lever allocator ran over.
    pub body: Body,
    /// The violations the oracle reported (the plant expects exactly
    /// [`ForgeViolation::RegisterOverwrite`]).
    pub violations: Vec<ForgeViolation>,
}

impl OverwritePlant {
    /// The body the plant was built from — feed it back through the honest
    /// [`drive_forge`] to see the clean allocation.
    #[must_use]
    pub const fn body(&self) -> &Body {
        &self.body
    }
}
