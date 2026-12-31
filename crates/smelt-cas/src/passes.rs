//! The `-O2` pass pipeline — the second half of §2.4.3's Forge emitter.
//!
//! §2.4.3 "Forge SSA emitter, two opt levels" of `docs/ARCHITECTURE.md`:
//!
//! > "-O2 (release): same SSA, full pass pipeline (inline, mem2reg, CSE/GVN,
//! >  LICM, BCE). The copy-and-patch tier was deleted: the `-O0` delta vs
//! >  stencils (~40 µs) is 2% of the budget; the front-end dominates."
//!
//! The pipeline runs over the same SSA body the [`-O0`](crate::emit)
//! pipeline consumes, in the plan's pass order ([`Pass::ORDER`]), and every
//! pass is a real transform over [`Body`] with an observable contract:
//!
//! * **[`inline`]** splices a callee that is on file at its call site — the
//!   callee's parameters become the call's arguments, its return value
//!   becomes the call's destination, and the call disappears. A callee that
//!   is not on file, or that spans several blocks, stays a call.
//! * **[`mem2reg`]** forwards a stored value to the loads that read it
//!   back: a load whose address has exactly one reaching store reads the
//!   stored handle — the load becomes a [`Op::Nop`] and its uses read the
//!   stored value. Values that live only in registers are what SSA already
//!   is; the memory half is what this pass removes.
//! * **[`cse`]** merges duplicate pure instructions (common-subexpression
//!   elimination / global value numbering): the later duplicate becomes a
//!   Nop and its uses read the first definition. Impure instructions —
//!   loads, stores, calls, checks — are never merged, however identical
//!   they look: merging them changes how many times an effect runs.
//! * **[`fold_consts`]** folds an instruction whose operands are all known
//!   [`Op::Const`] immediates — the pure comparisons, [`Op::Not`], and the
//!   pure bitwise/shift ops — into the constant result. A shift amount at
//!   or above the 64-bit word width is not well defined and is left alone;
//!   the impure ops (`Div`, `Rem`, the `*Ov` checks) are never folded.
//! * **[`licm`]** hoists loop-invariant pure instructions out of a
//!   back-edge loop to the top of the loop header. A pure instruction whose
//!   operands are all defined before the loop computes the same value on
//!   every iteration; moving it runs it once. Impure instructions stay —
//!   hoisting a store changes how many times the effect runs. Preheader
//!   block-splitting is the nightly driver's wiring; the seam hoists to the
//!   header top, which preserves the run-once property.
//! * **[`bce`]** removes a bounds check that provably cannot trap: a
//!   [`Op::Check`] whose value and limit are constants with value < limit.
//!
//! The oracle ([`drive_pipeline`]) applies the passes in the plan's order
//! and holds each step to its contract (§3.7): SSA must survive every pass
//! ([`PassViolation::SsaBroken`]), a reordered pipeline is
//! [`PassViolation::WrongOrder`], a dropped pass is
//! [`PassViolation::UnappliedPass`], a CSE that merged an impure
//! instruction is [`PassViolation::ImpureMerge`], and an LICM that moved an
//! impure instruction is [`PassViolation::ImpureHoist`]. The plants
//! ([`planted_wrong_order`], [`planted_skipped_pass`],
//! [`planted_impure_merge`], [`planted_impure_hoist`]) prove each check has
//! teeth.
//!
//! [`-O0` emitter]: crate::emit

use std::collections::{BTreeMap, BTreeSet};

use crate::forge::{Body, Inst, Op};

/// The fixture callee symbol, shared with the [`-O0`](crate::emit) fixture.
pub const CALLED_SYMBOL: u64 = crate::forge::CALLED_SYMBOL;

/// One `-O2` pass, in the plan's order. §2.4.3: "inline, mem2reg, CSE/GVN,
/// LICM, BCE".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    /// Splice an on-file callee at its call site.
    Inline,
    /// Forward stored values to the loads that read them back.
    Mem2Reg,
    /// Fold constant-operand pure instructions into their constant result.
    FoldConsts,
    /// Merge duplicate pure instructions (CSE / global value numbering).
    Cse,
    /// Hoist loop-invariant pure instructions to the loop header.
    Licm,
    /// Remove bounds checks that provably cannot trap.
    Bce,
}

impl Pass {
    /// The plan's pass order, verbatim from §2.4.3, with the W88 constant
    /// folding pass after `mem2reg` (which exposes constants) and before
    /// CSE/BCE (which consume them).
    pub const ORDER: [Pass; 6] = [
        Pass::Inline,
        Pass::Mem2Reg,
        Pass::FoldConsts,
        Pass::Cse,
        Pass::Licm,
        Pass::Bce,
    ];

    /// The plan's name for the pass.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Mem2Reg => "mem2reg",
            Self::FoldConsts => "fold-consts",
            Self::Cse => "CSE/GVN",
            Self::Licm => "LICM",
            Self::Bce => "BCE",
        }
    }

    /// The ops whose effect depends on how many times they run — the set
    /// neither [`cse`] nor [`licm`] may move.
    #[must_use]
    pub const fn is_impure(op: Op) -> bool {
        Op::is_impure(op)
    }
}

/// An invariant the pass-pipeline oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassViolation {
    /// The passes did not run in §2.4.3's order.
    WrongOrder,
    /// A plan-named pass never ran.
    UnappliedPass,
    /// A pass merged an impure instruction: the effect would run a
    /// different number of times.
    ImpureMerge,
    /// A pass hoisted an impure instruction out of a loop: the effect
    /// would run a different number of times.
    ImpureHoist,
    /// A pass left the body failing SSA verification.
    SsaBroken,
}

/// The facts one driven pipeline run reports: the applied passes with the
/// number of sites each transformed, and every violation the oracle found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineReport {
    /// The passes that ran, in the order they ran, with their site counts.
    pub applied: Vec<(Pass, usize)>,
    /// Every violation, in detection order. An honest run is empty.
    pub violations: Vec<PassViolation>,
}

/// The ops whose duplicate can be merged or whose instruction can be
/// hoisted without changing what the program does.
const fn is_pure(op: Op) -> bool {
    // The W56 growth: the -O2 table recognizes the pure word arithmetic
    // the emitter covers — the bitwise/shift ops are functions of their
    // operands alone (no machine flag, no memory, no panic edge), so CSE
    // and LICM may merge and hoist them exactly like Add/Sub/Mul. The
    // W54 trio's And/Or ride the same reconciliation growth (the merge
    // had dropped the W54 rows beside Xor's).
    matches!(
        op,
        Op::Const
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Xor
            | Op::And
            | Op::Or
            | Op::Shl
            | Op::Shr
            | Op::Sar
            | Op::CmpLt
            | Op::CmpEq
            | Op::CmpNe
            | Op::CmpLe
            | Op::CmpGt
            | Op::CmpGe
            | Op::Not
    )
}

/// Splice every call whose callee is on file. A callee qualifies when it
/// takes at most the call's two arguments, lives in one block, and ends in
/// exactly one return; anything else stays a call. Returns the number of
/// calls spliced.
pub fn inline(body: &mut Body, callees: &BTreeMap<u64, Body>) -> usize {
    let mut spliced = 0_usize;
    // Positions descend, so each splice leaves the earlier call sites
    // where the scan expects them.
    for position in (0..body.insts().len()).rev() {
        let Some(op) = body.insts()[position].op_enum() else {
            continue;
        };
        if op != Op::Call {
            continue;
        }
        let call = body.insts()[position];
        let Some(callee) = callees.get(&call.imm) else {
            continue;
        };
        if !single_block_return(callee) {
            continue;
        }
        // The W53 panic edges' rodata and data relocations do not splice:
        // a spliced copy would keep the callee's rodata offsets in the
        // caller's rodata space. The panic-edge callees are multi-block
        // and excluded above; this guard keeps any rodata-carrying body
        // out of the splicer too.
        if !callee.rodata().is_empty() || !callee.data_relocs().is_empty() {
            continue;
        }
        let Some(spliced_insts) = splice(call, callee, body) else {
            continue;
        };
        body.remove(position);
        for (offset, inst) in spliced_insts.into_iter().enumerate() {
            body.insert_raw(position + offset, inst);
        }
        spliced += 1;
    }
    spliced
}

/// The spliced form of one call: the callee's body with its parameters
/// replaced by the call's arguments and its return value becoming the
/// call's destination handle.
fn splice(call: Inst, callee: &Body, body: &mut Body) -> Option<Vec<Inst>> {
    let ret = callee.insts().last()?;
    if ret.op_enum() != Some(Op::Ret) {
        return None;
    }
    let arity = usize::try_from(callee.arity()).unwrap_or(0);
    if arity > 2 {
        return None;
    }
    let args = [call.a, call.b];
    let mut remap: BTreeMap<u32, u32> = BTreeMap::new();
    for (parameter, arg) in args.iter().enumerate().take(arity) {
        remap.insert(u32::try_from(parameter).unwrap_or(0), *arg);
    }
    let resolve = |handle: u32, remap: &mut BTreeMap<u32, u32>, body: &mut Body| -> u32 {
        if let Some(known) = remap.get(&handle) {
            return *known;
        }
        let fresh = body.alloc_handle();
        remap.insert(handle, fresh);
        fresh
    };
    let mut spliced_insts: Vec<Inst> = Vec::new();
    for inst in callee.insts().iter().take(callee.insts().len() - 1) {
        let a = resolve(inst.a, &mut remap, body);
        let b = resolve(inst.b, &mut remap, body);
        let mut rewritten = *inst;
        rewritten.a = a;
        rewritten.b = b;
        rewritten.block = call.block;
        if inst.defines().is_some() {
            rewritten.dst = resolve(inst.dst, &mut remap, body);
        }
        spliced_insts.push(rewritten);
    }
    // The value the callee returned becomes the call's destination: either
    // the spliced computation that defined it renames to `call.dst`, or the
    // callee returned an argument and every later use of `call.dst` reads
    // that argument.
    let returned = resolve(ret.a, &mut remap, body);
    if returned != call.dst {
        let renamed = spliced_insts
            .iter_mut()
            .find(|inst| inst.defines() == Some(returned));
        if let Some(inst) = renamed {
            inst.dst = call.dst;
        }
    }
    Some(spliced_insts)
}

/// Whether a callee is spliceable: one block ending in exactly one return.
fn single_block_return(callee: &Body) -> bool {
    let Some(last) = callee.insts().last() else {
        return false;
    };
    if last.op_enum() != Some(Op::Ret) {
        return false;
    }
    let block = last.block;
    let returns = callee
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Ret))
        .count();
    returns == 1
        && callee.insts().iter().all(|inst| {
            inst.block == block && (inst.op_enum() != Some(Op::Ret) || std::ptr::eq(inst, last))
        })
}

/// Forward stored values to the loads that read them back. A load whose
/// address has exactly one reaching store — no other store to the address,
/// no definition of the address between them — reads the stored value; the
/// load becomes a Nop and its uses read the stored handle. Returns the
/// number of loads promoted.
pub fn mem2reg(body: &mut Body) -> usize {
    let mut promoted = 0_usize;
    for position in 0..body.insts().len() {
        let Some(op) = body.insts()[position].op_enum() else {
            continue;
        };
        if op != Op::Load {
            continue;
        }
        let addr = body.insts()[position].a;
        let Some((reaching, stored)) = reaching_store(body, position, addr) else {
            continue;
        };
        let loaded = body.insts()[position].dst;
        // Every later use of the loaded value reads the stored value.
        for inst in &mut body.insts_mut()[position + 1..] {
            if inst.a == loaded {
                inst.a = stored;
            }
            if inst.b == loaded {
                inst.b = stored;
            }
        }
        body.insts_mut()[position] = Inst::nop(body.insts()[position].block);
        let _ = reaching;
        promoted += 1;
    }
    promoted
}

/// The position and stored handle of the one store to `addr` that reaches
/// `position`, when no competing store or address redefinition intervenes.
fn reaching_store(body: &Body, position: usize, addr: u32) -> Option<(usize, u32)> {
    let mut reaching: Option<(usize, u32)> = None;
    for (at, inst) in body.insts().iter().take(position).enumerate() {
        let op = inst.op_enum()?;
        if op == Op::Store && inst.a == addr {
            reaching = Some((at, inst.b));
        } else if inst.defines() == Some(addr) {
            // The address itself is recomputed: earlier stores are dead.
            reaching = None;
        }
    }
    reaching
}

/// The Forge word width: shift amounts at or above this are undefined.
const WORD_BITS: u64 = 64;

/// Fold instructions whose operands are all known [`Op::Const`] immediates
/// into the constant result. The folded families are the pure comparisons
/// ([`Op::CmpLt`], [`Op::CmpEq`], [`Op::CmpNe`], [`Op::CmpLe`], [`Op::CmpGt`],
/// [`Op::CmpGe`]), [`Op::Not`], and the pure word ops ([`Op::Xor`],
/// [`Op::And`], [`Op::Or`], [`Op::Shl`], [`Op::Shr`], [`Op::Sar`]). A shift by at least
/// [`WORD_BITS`] is not well defined and is left alone; the impure ops
/// (`Div`, `Rem`, the `*Ov` checks) are never folded. Folds to a fixed
/// point so a second run rewrites nothing. Returns the number of
/// instructions rewritten.
pub fn fold_consts(body: &mut Body) -> usize {
    let mut folded = 0_usize;
    loop {
        let constants: BTreeMap<u32, u64> = body
            .insts()
            .iter()
            .filter(|inst| inst.op_enum() == Some(Op::Const))
            .map(|inst| (inst.dst, inst.imm))
            .collect();
        let mut progress = 0_usize;
        for position in 0..body.insts().len() {
            let inst = body.insts()[position];
            let Some(op) = inst.op_enum() else {
                continue;
            };
            let Some(value) = fold_value(op, inst.a, inst.b, &constants) else {
                continue;
            };
            body.insts_mut()[position] = Inst::const_(inst.block, value).with_dst(inst.dst);
            progress += 1;
        }
        folded += progress;
        if progress == 0 {
            return folded;
        }
    }
}

/// The constant value of `op` over `a`/`b`, when both operands are known
/// constants and the result is well defined.
fn fold_value(op: Op, a: u32, b: u32, constants: &BTreeMap<u32, u64>) -> Option<u64> {
    let left = *constants.get(&a)?;
    match op {
        Op::Not => Some(!left),
        Op::CmpLt
        | Op::CmpEq
        | Op::CmpNe
        | Op::CmpLe
        | Op::CmpGt
        | Op::CmpGe
        | Op::Xor
        | Op::And
        | Op::Or
        | Op::Shl
        | Op::Shr
        | Op::Sar => fold_binary(op, left, *constants.get(&b)?),
        _ => None,
    }
}

/// The constant result of one binary pure op, or `None` when the op is
/// not foldable or the result is undefined.
fn fold_binary(op: Op, a: u64, b: u64) -> Option<u64> {
    match op {
        Op::CmpLt => Some(u64::from(a.cast_signed() < b.cast_signed())),
        Op::CmpEq => Some(u64::from(a == b)),
        Op::CmpNe => Some(u64::from(a != b)),
        Op::CmpLe => Some(u64::from(a.cast_signed() <= b.cast_signed())),
        Op::CmpGt => Some(u64::from(a.cast_signed() > b.cast_signed())),
        Op::CmpGe => Some(u64::from(a.cast_signed() >= b.cast_signed())),
        Op::Xor => Some(a ^ b),
        Op::And => Some(a & b),
        Op::Or => Some(a | b),
        Op::Shl if b < WORD_BITS => Some(a << b),
        Op::Shr if b < WORD_BITS => Some(a >> b),
        Op::Sar if b < WORD_BITS => Some((a.cast_signed() >> b).cast_unsigned()),
        _ => None,
    }
}

/// Merge duplicate pure instructions. The later duplicate becomes a Nop
/// and its uses read the first definition; impure instructions are never
/// merged. Returns the number of duplicates removed.
pub fn cse(body: &mut Body) -> usize {
    merge_duplicates(body, false)
}

/// Merge duplicate instructions, pure or — under the §3.7 lever — impure.
fn merge_duplicates(body: &mut Body, impure: bool) -> usize {
    let mut merged = 0_usize;
    // Scan ascending; a pure op's canonical key is (op, a, b, imm) — the
    // immediate rides the key because a Const's identity is its value —
    // and the first definition wins.
    let mut seen: BTreeMap<(u32, u32, u32, u64), u32> = BTreeMap::new();
    for position in 0..body.insts().len() {
        let Some(op) = body.insts()[position].op_enum() else {
            continue;
        };
        let mergeable = is_pure(op) || (impure && Op::is_impure(op));
        if !mergeable {
            continue;
        }
        let inst = body.insts()[position];
        let key = (inst.op, inst.a, inst.b, inst.imm);
        if let Some(&canonical) = seen.get(&key) {
            for later in &mut body.insts_mut()[position..] {
                if later.a == inst.dst {
                    later.a = canonical;
                }
                if later.b == inst.dst {
                    later.b = canonical;
                }
            }
            body.insts_mut()[position] = Inst::nop(inst.block);
            merged += 1;
        } else {
            seen.insert(key, inst.dst);
        }
    }
    merged
}

/// Hoist loop-invariant pure instructions to the top of the loop header. A
/// loop is a back edge — a branch whose target block is at or before the
/// branching block; the loop's body is that target block. A pure
/// instruction in the body whose operands are all defined before the
/// header runs the same computation every iteration and moves to the
/// header's first position. Impure instructions stay. Returns the number
/// hoisted.
pub fn licm(body: &mut Body) -> usize {
    hoist_invariants(body, false)
}

/// Hoist invariants, pure or — under the §3.7 lever — impure too.
fn hoist_invariants(body: &mut Body, impure: bool) -> usize {
    // The innermost back edge: scan ascending, the last back edge closes
    // the innermost loop this seam models.
    let mut back_edge: Option<(u32, usize)> = None;
    for (at, inst) in body.insts().iter().enumerate() {
        let Some(op) = inst.op_enum() else {
            continue;
        };
        if !matches!(op, Op::Br | Op::Bz) {
            continue;
        }
        let Ok(target) = u32::try_from(inst.imm) else {
            continue;
        };
        if target <= inst.block {
            back_edge = Some((target, at));
        }
    }
    let Some((header, _)) = back_edge else {
        return 0;
    };
    let header_at = body
        .insts()
        .iter()
        .position(|inst| inst.block == header)
        .unwrap_or(body.insts().len());
    // Candidates: instructions strictly after the header's first position,
    // in loop blocks, whose operands are all defined before the header or
    // by a candidate already chosen this round — so a store whose value is
    // a hoisted computation follows it out (and, under the §3.7 lever, is
    // caught; the honest pass only chooses pure instructions).
    let mut candidates: Vec<Inst> = Vec::new();
    loop {
        let chosen: BTreeSet<u32> = candidates.iter().filter_map(Inst::defines).collect();
        let mut progress = false;
        for inst in body.insts().iter().skip(header_at + 1) {
            if inst.block != header {
                continue;
            }
            if candidates.contains(inst) {
                continue;
            }
            let Some(op) = inst.op_enum() else {
                continue;
            };
            let movable = is_pure(op) || (impure && Op::is_impure(op));
            if !movable {
                continue;
            }
            let defined_outside = [inst.a, inst.b].iter().all(|operand| {
                operand < &body.arity()
                    || body
                        .insts()
                        .iter()
                        .take(header_at)
                        .any(|def| def.defines() == Some(*operand))
                    || chosen.contains(operand)
            });
            if defined_outside {
                candidates.push(*inst);
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    if candidates.is_empty() {
        return 0;
    }
    let hoisted = candidates.len();
    let hoisted_ids: BTreeSet<u32> = candidates.iter().filter_map(Inst::defines).collect();
    body.retain(|inst| !inst.defines().is_some_and(|dst| hoisted_ids.contains(&dst)));
    for (offset, inst) in candidates.iter().enumerate() {
        body.insert_raw(header_at + offset, *inst);
    }
    hoisted
}

/// Remove bounds checks that provably cannot trap: a [`Op::Check`] whose
/// value and limit are constants with value < limit. Returns the number of
/// checks removed.
pub fn bce(body: &mut Body) -> usize {
    let mut removed = 0_usize;
    let constants: BTreeMap<u32, u64> = body
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Const))
        .map(|inst| (inst.dst, inst.imm))
        .collect();
    for position in 0..body.insts().len() {
        if body.insts()[position].op_enum() != Some(Op::Check) {
            continue;
        }
        let inst = body.insts()[position];
        let Some(value) = constants.get(&inst.a) else {
            continue;
        };
        let Some(limit) = constants.get(&inst.b) else {
            continue;
        };
        if value < limit {
            body.insts_mut()[position] = Inst::nop(inst.block);
            removed += 1;
        }
    }
    removed
}

/// Drive the §2.4.3 pipeline: the honest run applies every pass in the
/// plan's order and holds each step to its contract.
#[must_use]
pub fn drive_pipeline(body: &Body, callees: &BTreeMap<u64, Body>) -> PipelineReport {
    drive_pipeline_lever(body, callees, &Pass::ORDER, false, false)
}

/// [`drive_pipeline`] with the §3.7 levers: `order` replaces the plan's
/// order (a reordered or truncated schedule), `impure_cse` lets CSE merge
/// impure instructions, and `impure_licm` lets LICM hoist them — the
/// planted bugs the step contracts exist to catch.
#[must_use]
pub fn drive_pipeline_lever(
    body: &Body,
    callees: &BTreeMap<u64, Body>,
    order: &[Pass],
    impure_cse: bool,
    impure_licm: bool,
) -> PipelineReport {
    let mut violations = Vec::new();
    if order.len() < Pass::ORDER.len() {
        violations.push(PassViolation::UnappliedPass);
    } else if order != Pass::ORDER.as_slice() {
        violations.push(PassViolation::WrongOrder);
    }
    let mut applied = Vec::new();
    let mut current = body.clone();
    for &pass in order {
        // The step contract is checked differentially: the honest pass is
        // the reference, and the lever's extra sites are exactly the
        // impure ones it moved — the same reference-checked form the
        // scheduler oracle uses.
        let (count, impure_sites) = match pass {
            Pass::Inline => (inline(&mut current, callees), 0_usize),
            Pass::Mem2Reg => (mem2reg(&mut current), 0),
            Pass::FoldConsts => (fold_consts(&mut current), 0),
            Pass::Cse => {
                let mut reference = current.clone();
                let honest = merge_duplicates(&mut reference, false);
                let levered = merge_duplicates(&mut current, impure_cse);
                (levered, levered.saturating_sub(honest))
            }
            Pass::Licm => {
                let mut reference = current.clone();
                let honest = hoist_invariants(&mut reference, false);
                let levered = hoist_invariants(&mut current, impure_licm);
                (levered, levered.saturating_sub(honest))
            }
            Pass::Bce => (bce(&mut current), 0),
        };
        if !crate::forge::verify(&current).is_empty() {
            violations.push(PassViolation::SsaBroken);
        }
        if pass == Pass::Cse && impure_sites > 0 {
            // Merged impure instructions: the effect would run a different
            // number of times.
            violations.push(PassViolation::ImpureMerge);
        }
        if pass == Pass::Licm && impure_sites > 0 {
            // Hoisted impure instructions: the effect would run a different
            // number of times.
            violations.push(PassViolation::ImpureHoist);
        }
        applied.push((pass, count));
    }
    PipelineReport {
        applied,
        violations,
    }
}

/// The §2.4.3 fixture: a pre-loop block with a provable bounds check, a
/// duplicate pure add, two impure loads, two calls to the on-file callee,
/// a seeding store, and a one-block loop whose load reads the stored value
/// back, whose multiply is therefore loop-invariant after mem2reg, and
/// whose store must stay per-iteration. Every plan-named pass fires: the
/// honest drive reports `(Inline, 2), (Mem2Reg, 1), (Cse, 1), (Licm, 1),
/// (Bce, 1)` and no violations.
#[must_use]
pub fn pipeline_schedule() -> (Body, BTreeMap<u64, Body>) {
    let mut body = Body::new(2); // h0 = ptr, h1 = limit
    // Block 0: the pre-loop section.
    let ten = body.push(Inst::const_(0, 10));
    let hundred = body.push(Inst::const_(0, 100));
    body.push(Inst::check(0, ten, hundred)); // BCE: 10 < 100 always holds
    let _first = body.push(Inst::add(0, ten, ten)); // CSE's canonical add
    let second = body.push(Inst::add(0, ten, ten)); // CSE's duplicate
    let consumed = body.push(Inst::add(0, second, ten)); // the duplicate's use
    let _ = consumed;
    let outer1 = body.push(Inst::load(0, 1)); // impure pair: never merged
    let outer2 = body.push(Inst::load(0, 1));
    let both = body.push(Inst::add(0, outer1, outer2));
    let _ = both;
    let first_call = body.push(Inst::call(0, CALLED_SYMBOL, 1, ten));
    let second_call = body.push(Inst::call(0, CALLED_SYMBOL, 1, ten));
    let combined = body.push(Inst::add(0, first_call, second_call));
    let _ = combined;
    body.push(Inst::store(0, 0, ten)); // seeds the loop load
    body.push(Inst::br(0, 1));
    // Block 1: the loop body, closed by the back edge.
    let reloaded = body.push(Inst::load(1, 0)); // mem2reg forwards `ten`
    let invariant = body.push(Inst::mul(1, reloaded, ten)); // LICM hoists
    body.push(Inst::store(1, 0, invariant)); // stays per-iteration
    let used = body.push(Inst::add(1, invariant, 1)); // keeps it live
    let _ = used;
    body.push(Inst::br(1, 1)); // the back edge

    let mut callee = Body::new(2);
    let product = callee.push(Inst::mul(0, 0, 1));
    callee.push(Inst::ret(0, product));
    let callees = BTreeMap::from([(CALLED_SYMBOL, callee)]);
    (body, callees)
}

/// The planted-bug control for the plan's pass order: the pipeline re-run
/// with CSE before mem2reg. A correct oracle reports
/// [`PassViolation::WrongOrder`].
#[must_use]
pub fn planted_wrong_order() -> PipelineReport {
    let (body, callees) = pipeline_schedule();
    let order = [
        Pass::Inline,
        Pass::Mem2Reg,
        Pass::Cse,
        Pass::FoldConsts,
        Pass::Licm,
        Pass::Bce,
    ];
    drive_pipeline_lever(&body, &callees, &order, false, false)
}

/// The planted-bug control for a dropped pass: the pipeline re-run without
/// BCE. A correct oracle reports [`PassViolation::UnappliedPass`].
#[must_use]
pub fn planted_skipped_pass() -> PipelineReport {
    let (body, callees) = pipeline_schedule();
    let order = [Pass::Inline, Pass::Mem2Reg, Pass::Cse, Pass::Licm];
    drive_pipeline_lever(&body, &callees, &order, false, false)
}

/// The planted-bug control for impure merging: the pipeline re-run with a
/// CSE that merges the two identical arg1 loads. A correct oracle reports
/// [`PassViolation::ImpureMerge`].
#[must_use]
pub fn planted_impure_merge() -> PipelineReport {
    let (body, callees) = pipeline_schedule();
    drive_pipeline_lever(&body, &callees, &Pass::ORDER, true, false)
}

/// The planted-bug control for impure hoisting: the pipeline re-run with
/// an LICM that hoists the loop store to the header top. A correct oracle
/// reports [`PassViolation::ImpureHoist`].
#[must_use]
pub fn planted_impure_hoist() -> PipelineReport {
    let (body, callees) = pipeline_schedule();
    drive_pipeline_lever(&body, &callees, &Pass::ORDER, false, true)
}
