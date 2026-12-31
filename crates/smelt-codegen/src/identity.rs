//! The W10b identity derivation: compile keys from live `rustc_middle`
//! MIR (§2.4.2).
//!
//! §2.4.2 fixes the two identities; the deliverable here is the first:
//!
//! > "**Compile identity** (keys code records + ICF): normalized MIR body
//! >  + callee *interfaces* (layout+shape) + consts-by-value + codegen
//! >  settings. No path, no name spelling, no item order; locals by
//! >  binding index."
//!
//! The cas core ([`compile_key`]) owns the key formula; this module feeds
//! it: every body owner's MIR is walked once and reduced to a
//! deterministic normalized byte stream — statement and terminator kinds,
//! places by binding index and projection shape, operand shapes, consts by
//! value, callee interfaces by signature shape — hashed under
//! [`smelt_cas::Key::of`], then folded into the plan's formula with the
//! session's tier, target, panic strategy, and the plugin version as
//! `producer_id`.
//!
//! What the normalization deliberately leaves out, per the plan's "no
//! path, no name spelling, no item order": spans, `VarDebugInfo` (it
//! carries local names — exactly the spelling INV-04 excludes), symbol and
//! def-path strings, def ids (a `DefIndex` is HIR order, so an inserted
//! item would otherwise look like a rebuild), user type annotations, and
//! item order (the record is the sorted key set). `Downcast`'s variant
//! *symbol* is likewise dropped — the variant index is the structure. The
//! D-04 subset is honest about its edges: constructs outside the subset —
//! inline asm, generators' spread args, coverage counters — hash a fixed
//! marker with their structural shape, deterministically, and grow by
//! explicit sub-orders, never silently. Enum arms the walk does not
//! enumerate carry the opaque discriminant's hash as their tag: the §6
//! toolchain pin makes that stable for a toolchain generation, and a bump
//! order re-derives identities (D-01) — never a wrong key.
//!
//! [`compile_key`]: smelt_cas::compile_key

use rustc_middle::mir;
use rustc_middle::ty::{Ty, TyCtxt};
use smelt_cas::{CompileId, IdentityRecord, Key, Panic, Producer, Target, Tier, compile_key};

/// The producer identity (§2.4.2 `producer_id` = the plugin version): a
/// stable 64-bit fold of this crate's version string, so an ingot from one
/// producer is never served as another's.
#[must_use]
///
/// # Panics
///
/// Panics never in practice: the fold is a 32-byte key, and its first 8
/// bytes always exist — the `expect` guards the slicing arithmetic, not a
/// runtime condition.
pub fn producer_id() -> Producer {
    let folded = Key::domain("smelt producer 1", &[env!("CARGO_PKG_VERSION").as_bytes()]);
    let raw: [u8; 8] = folded
        .as_bytes()
        .first_chunk::<8>()
        .expect("a 32-byte key has an 8-byte prefix")
        .to_owned();
    Producer::new(u64::from_le_bytes(raw))
}

/// The session's tier (§2.4.3): `-C opt-level=0` is the dev tier, every
/// stronger level the release tier.
pub(crate) fn tier_of(tcx: TyCtxt<'_>) -> Tier {
    match tcx.sess.opts.optimize {
        rustc_session::config::OptLevel::No => Tier::Dev,
        _ => Tier::Release,
    }
}

/// The session's panic strategy, folded into the key (§2.4.2).
pub(crate) fn panic_of(tcx: TyCtxt<'_>) -> Result<Panic, String> {
    match tcx.sess.panic_strategy() {
        rustc_target::spec::PanicStrategy::Unwind => Ok(Panic::Unwind),
        rustc_target::spec::PanicStrategy::Abort => Ok(Panic::Abort),
        other @ rustc_target::spec::PanicStrategy::ImmediateAbort => Err(format!(
            "the panic strategy `{other:?}` has no plan-named key code"
        )),
    }
}

/// The session's target triple mapped onto the plan's target classes
/// (§4.3 names the three). A triple outside the plan's classes is an
/// honest miss: the identity is not derivable, and the crate falls back
/// with the reason recorded (§2.4.5), never a wrong key.
pub(crate) fn target_of(tcx: TyCtxt<'_>) -> Result<Target, String> {
    let triple = tcx.sess.opts.target_triple.tuple().to_owned();
    match triple.as_str() {
        "aarch64-apple-darwin" => Ok(Target::AppleSilicon),
        "aarch64-unknown-linux-gnu" => Ok(Target::LinuxArm64),
        "x86_64-unknown-linux-gnu" => Ok(Target::LinuxX86_64),
        other => Err(format!(
            "the target triple `{other}` has no plan-named key code"
        )),
    }
}

/// The crate's identity record (§2.4.2, W10b): one compile key per body
/// owner, derived from the live MIR, in the record's sorted set — no item
/// names, no item order (INV-03: the derivation is deterministic, the
/// record is the sorted set).
///
/// # Errors
///
/// Returns the honest miss reason when the session's codegen settings have
/// no plan-named key code — the caller records the miss and falls back
/// (§2.4.5), never a wrong key.
pub fn crate_identity(tcx: TyCtxt<'_>) -> Result<IdentityRecord, String> {
    let tier = tier_of(tcx);
    let panic = panic_of(tcx)?;
    let target = target_of(tcx)?;
    let producer = producer_id();

    let mut bodies: Vec<_> = tcx.mir_keys(()).iter().copied().collect();
    bodies.sort_by_key(|def| def.local_def_index);
    let mut keys = Vec::with_capacity(bodies.len());
    for def in bodies {
        // Const/static initializers have no code identity of their own —
        // the record keys the bodies codegen executes (§2.4.2), and
        // `optimized_mir` refuses the rest.
        match tcx.hir_body_const_context(def) {
            None | Some(rustc_hir::ConstContext::ConstFn) => {}
            Some(_) => continue,
        }
        let body = tcx.optimized_mir(def);
        let compile_id = body_identity(tcx, body);
        keys.push(compile_key(&compile_id, tier, target, panic, producer));
    }
    Ok(IdentityRecord::new(keys))
}

/// One body owner's compile identity (§2.4.2): the normalized MIR body
/// hashed under [`smelt_cas::Key::of`], as a [`CompileId`]. The crate
/// record ([`crate_identity`]) and the W12 ingot emit fold the same
/// derivation into their keys, so an ingot's key always names the
/// identity-derived key of the body it carries (INV-01).
#[must_use]
pub fn body_identity<'tcx>(tcx: TyCtxt<'tcx>, body: &'tcx mir::Body<'tcx>) -> CompileId {
    compile_id_of_normalized(&normalized_body(tcx, body))
}

/// The normalized byte stream one body hashes under (W121): the compile
/// identity and the selection's `CodeId` both fold these bytes, so the
/// fused session derivation computes the stream ONCE per body instead of
/// re-walking the MIR for each derivation.
pub(crate) fn normalized_body<'tcx>(tcx: TyCtxt<'tcx>, body: &'tcx mir::Body<'tcx>) -> Vec<u8> {
    let mut normalized = Vec::new();
    hash_body(&mut normalized, tcx, body);
    normalized
}

/// The compile identity of a normalized body stream.
pub(crate) fn compile_id_of_normalized(normalized: &[u8]) -> CompileId {
    CompileId::from_bytes(*Key::of(normalized).as_bytes())
}

/// A deterministic tag for an enum arm the walk does not enumerate: the
/// discriminant's opaque hash folds into the stream. `DefaultHasher::new`
/// carries fixed keys, so the value is stable for the pinned toolchain
/// (§6); no `unsafe`, no API assumptions.
fn marker_of<T>(value: &T) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::mem::discriminant(value).hash(&mut hasher);
    hasher.finish()
}

fn tag(out: &mut Vec<u8>, kind: u8) {
    out.push(kind);
}

fn u32_field(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn u64_field(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn usize_field(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(&u64::try_from(value).unwrap_or(u64::MAX).to_le_bytes());
}

/// The recursion guard for type-shape hashing: a type that re-enters
/// itself hashes a fixed marker, so recursive types are deterministic and
/// the walk is bounded.
pub(crate) struct Shapes {
    visiting: Vec<rustc_span::def_id::DefId>,
    depth: usize,
    nodes: usize,
}

/// The per-body type-shape walk's node budget: a deterministic cap so a
/// recursive or densely shared type graph cannot expand without bound.
/// Past the budget every further shape folds to the marker, keeping the
/// derivation finite and content-addressed.
const TYPE_NODE_BUDGET: usize = 65_536;

impl Shapes {
    pub(crate) fn new() -> Self {
        Self {
            visiting: Vec::new(),
            depth: 0,
            nodes: 0,
        }
    }

    /// Account for one type node in this body's shape walk; `false` means
    /// the budget is exhausted and the caller hashes the marker instead.
    fn allow_type(&mut self) -> bool {
        if self.nodes >= TYPE_NODE_BUDGET {
            return false;
        }
        self.nodes += 1;
        true
    }

    /// Enter `def`'s shape; `false` means the walk already carries it (or
    /// the depth bound tripped) and the caller hashes the marker instead.
    fn enter(&mut self, def: rustc_span::def_id::DefId) -> bool {
        if self.visiting.contains(&def) || self.depth > 64 {
            return false;
        }
        self.visiting.push(def);
        self.depth += 1;
        true
    }

    fn leave(&mut self) {
        self.visiting.pop();
        self.depth -= 1;
    }
}

/// Hash a MIR body into the normalized stream: locals by binding index and
/// type shape, then blocks in index order — statements and terminators,
/// spans excluded (§2.4.2 "no path, no name spelling"). `VarDebugInfo` is
/// not read at all: it carries local names, and names are spelling.
pub(crate) fn hash_body<'tcx>(out: &mut Vec<u8>, tcx: TyCtxt<'tcx>, body: &'tcx mir::Body<'tcx>) {
    let mut shapes = Shapes::new();
    tag(out, b'B');
    // A coroutine's spread argument is a binding index, not a name.
    match body.spread_arg {
        Some(local) => {
            tag(out, b'M');
            usize_field(out, local.as_usize());
        }
        None => tag(out, b'0'),
    }
    u32_field(
        out,
        u32::try_from(body.local_decls.len()).unwrap_or(u32::MAX),
    );
    for (local, decl) in body.local_decls.iter_enumerated() {
        tag(out, b'L');
        usize_field(out, local.as_usize());
        hash_ty(out, tcx, decl.ty, &mut shapes);
    }
    u32_field(
        out,
        u32::try_from(body.basic_blocks.len()).unwrap_or(u32::MAX),
    );
    for (block, data) in body.basic_blocks.iter_enumerated() {
        tag(out, b'b');
        usize_field(out, block.as_usize());
        u32_field(
            out,
            u32::try_from(data.statements.len()).unwrap_or(u32::MAX),
        );
        for statement in &data.statements {
            hash_statement(out, tcx, statement, &mut shapes);
        }
        hash_terminator(out, tcx, &data.terminator, &mut shapes);
    }
}

fn hash_statement<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    statement: &mir::Statement<'tcx>,
    shapes: &mut Shapes,
) {
    use rustc_middle::mir::StatementKind;
    match &statement.kind {
        StatementKind::Assign(assign) => {
            tag(out, b'=');
            hash_place(out, tcx, &assign.0, shapes);
            hash_rvalue(out, tcx, &assign.1, shapes);
        }
        StatementKind::FakeRead(boxed) => {
            // The payload is the boxed pair; the cause is a tag, the place
            // is structure.
            let (cause, place) = &**boxed;
            tag(out, b'f');
            u64_field(out, marker_of(cause));
            hash_place(out, tcx, place, shapes);
        }
        StatementKind::SetDiscriminant {
            place,
            variant_index,
        } => {
            tag(out, b'd');
            hash_place(out, tcx, place, shapes);
            u32_field(out, variant_index.as_u32());
        }
        StatementKind::StorageLive(local) => {
            tag(out, b'+');
            usize_field(out, local.as_usize());
        }
        StatementKind::StorageDead(local) => {
            tag(out, b'-');
            usize_field(out, local.as_usize());
        }
        StatementKind::PlaceMention(place) => {
            tag(out, b'm');
            hash_place(out, tcx, place, shapes);
        }
        StatementKind::AscribeUserType(_, variance) => {
            // The user annotation is bookkeeping, not code: the marker
            // keeps it deterministic and out of the identity.
            tag(out, b'a');
            u64_field(out, marker_of(variance));
        }
        StatementKind::Coverage(coverage) => {
            // Coverage carries spans and kind ids; it is observability,
            // not behaviour — the marker keeps it out of the identity (a
            // coverage-count change compiles nothing, INV-04).
            tag(out, b'c');
            u64_field(out, marker_of(coverage));
        }
        StatementKind::Intrinsic(intrinsic) => {
            tag(out, b'i');
            match &**intrinsic {
                mir::NonDivergingIntrinsic::Assume(operand) => {
                    tag(out, b'A');
                    hash_operand(out, tcx, operand, shapes);
                }
                mir::NonDivergingIntrinsic::CopyNonOverlapping(boxed) => {
                    tag(out, b'C');
                    hash_operand(out, tcx, &boxed.src, shapes);
                    hash_operand(out, tcx, &boxed.dst, shapes);
                    hash_operand(out, tcx, &boxed.count, shapes);
                }
            }
        }
        StatementKind::ConstEvalCounter => tag(out, b'E'),
        StatementKind::Nop => tag(out, b'n'),
        other @ StatementKind::BackwardIncompatibleDropHint { .. } => {
            // The drop hint is a hygiene marker, not code: the tag keeps
            // the stream deterministic without pretending support.
            tag(out, b'h');
            u64_field(out, marker_of(other));
        }
    }
}

/// The `Call` arm's payload, bundled so the extracted helper stays within
/// the argument budget: the callee, the arguments (spans excluded, §2.4.2
/// "no path"), the destination, and the unwind plan.
struct CallArm<'tcx> {
    func: &'tcx mir::Operand<'tcx>,
    args: &'tcx [rustc_span::Spanned<mir::Operand<'tcx>>],
    destination: &'tcx mir::Place<'tcx>,
    target: Option<mir::BasicBlock>,
    unwind: mir::UnwindAction,
    call_source: &'tcx rustc_middle::mir::CallSource,
    fn_span: rustc_span::Span,
}

/// The `Call` arm's body, extracted so the terminator match stays within
/// the line budget.
fn hash_call_arm<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    arm: &CallArm<'tcx>,
    shapes: &mut Shapes,
) {
    tag(out, b'K');
    hash_operand(out, tcx, arm.func, shapes);
    u32_field(out, u32::try_from(arm.args.len()).unwrap_or(u32::MAX));
    for arg in arm.args {
        // The `Spanned` wrapper's span is excluded; the operand is the
        // structure (§2.4.2 "no path").
        hash_operand(out, tcx, &arg.node, shapes);
    }
    hash_place(out, tcx, arm.destination, shapes);
    match arm.target {
        Some(target) => usize_field(out, target.as_usize()),
        None => u32_field(out, u32::MAX),
    }
    hash_unwind(out, arm.unwind);
    u64_field(out, marker_of(arm.call_source));
    // `fn_span` is a span: excluded (§2.4.2 "no path").
    let _ = arm.fn_span;
}

/// The unwind plan: continue, unreachable, terminate (reason is a tag),
/// or clean up at a block (§2.4.2; the structural shape rides the stream).
fn hash_unwind(out: &mut Vec<u8>, unwind: mir::UnwindAction) {
    match unwind {
        mir::UnwindAction::Continue => tag(out, b'u'),
        mir::UnwindAction::Unreachable => tag(out, b'0'),
        mir::UnwindAction::Terminate(reason) => {
            tag(out, b'x');
            u64_field(out, marker_of(&reason));
        }
        mir::UnwindAction::Cleanup(target) => {
            tag(out, b'w');
            usize_field(out, target.as_usize());
        }
    }
}

/// The `Assert` arm's payload, bundled so the extracted helper stays
/// within the argument budget.
struct AssertArm<'tcx> {
    cond: &'tcx mir::Operand<'tcx>,
    expected: bool,
    msg: &'tcx mir::AssertKind<mir::Operand<'tcx>>,
    target: mir::BasicBlock,
    unwind: mir::UnwindAction,
}

/// The `Assert` arm's body: the condition, its expected bit, the assert
/// kind, and the unwind plan (§2.4.2: the behaviour, not the diagnostic).
fn hash_assert_arm<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    arm: &AssertArm<'tcx>,
    shapes: &mut Shapes,
) {
    tag(out, b'A');
    hash_operand(out, tcx, arm.cond, shapes);
    tag(out, u8::from(arm.expected));
    hash_assert_message(out, tcx, arm.msg, shapes);
    usize_field(out, arm.target.as_usize());
    hash_unwind(out, arm.unwind);
}

/// The `SwitchInt` arm: the discriminant operand and the (value, target)
/// table, in the order the targets carry (§2.4.2).
fn hash_switch_int<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    discr: &mir::Operand<'tcx>,
    targets: &mir::SwitchTargets,
    shapes: &mut Shapes,
) {
    tag(out, b's');
    hash_operand(out, tcx, discr, shapes);
    u32_field(
        out,
        u32::try_from(targets.iter().count()).unwrap_or(u32::MAX),
    );
    for (value, target) in targets.iter() {
        out.extend_from_slice(&value.to_le_bytes());
        usize_field(out, target.as_usize());
    }
}

/// The `TailCall` arm: the callee and its arguments, spans excluded
/// (§2.4.2 "no path").
fn hash_tail_call<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    func: &mir::Operand<'tcx>,
    args: &'tcx [rustc_span::Spanned<mir::Operand<'tcx>>],
    fn_span: rustc_span::Span,
    shapes: &mut Shapes,
) {
    tag(out, b'T');
    hash_operand(out, tcx, func, shapes);
    u32_field(out, u32::try_from(args.len()).unwrap_or(u32::MAX));
    for arg in args {
        hash_operand(out, tcx, &arg.node, shapes);
    }
    let _ = fn_span;
}

fn hash_terminator<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    terminator: &'tcx mir::Terminator<'tcx>,
    shapes: &mut Shapes,
) {
    use rustc_middle::mir::TerminatorKind;
    match &terminator.kind {
        TerminatorKind::Goto {
            target,
            loop_hint_attrs,
        } => {
            tag(out, b'g');
            usize_field(out, target.as_usize());
            // Unroll hints change codegen, so they are part of the
            // compile identity: their count rides the stream (names
            // would be spelling; there are none).
            u32_field(
                out,
                u32::try_from(loop_hint_attrs.len()).unwrap_or(u32::MAX),
            );
        }
        TerminatorKind::SwitchInt { discr, targets } => {
            hash_switch_int(out, tcx, discr, targets, shapes);
        }
        TerminatorKind::UnwindResume => tag(out, b'q'),
        TerminatorKind::UnwindTerminate(reason) => {
            tag(out, b'x');
            u64_field(out, marker_of(&reason));
        }
        TerminatorKind::Return => tag(out, b'R'),
        TerminatorKind::Unreachable => tag(out, b'U'),
        TerminatorKind::Drop {
            place,
            target,
            unwind,
            replace,
            drop: goto,
        } => {
            tag(out, b'e');
            hash_place(out, tcx, place, shapes);
            usize_field(out, target.as_usize());
            hash_unwind(out, *unwind);
            tag(out, u8::from(*replace));
            match goto {
                Some(goto) => usize_field(out, goto.as_usize()),
                None => u32_field(out, u32::MAX),
            }
        }
        TerminatorKind::Call {
            func,
            args,
            destination,
            target,
            unwind,
            call_source,
            fn_span,
        } => hash_call_arm(
            out,
            tcx,
            &CallArm {
                func,
                args,
                destination,
                target: *target,
                unwind: *unwind,
                call_source,
                fn_span: *fn_span,
            },
            shapes,
        ),
        TerminatorKind::Assert {
            cond,
            expected,
            msg,
            target,
            unwind,
        } => hash_assert_arm(
            out,
            tcx,
            &AssertArm {
                cond,
                expected: *expected,
                msg,
                target: *target,
                unwind: *unwind,
            },
            shapes,
        ),
        TerminatorKind::InlineAsm { .. } => {
            // Outside the D-04 subset: the marker is the honest record of
            // the unsupported construct (D-04: "the subset grows by
            // explicit sub-orders, never silently").
            tag(out, b'!');
        }
        TerminatorKind::TailCall {
            func,
            args,
            fn_span,
        } => {
            hash_tail_call(out, tcx, func, args, *fn_span, shapes);
        }
        other => {
            tag(out, b'?');
            u64_field(out, marker_of(other));
        }
    }
}

fn hash_assert_message<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    msg: &mir::AssertKind<mir::Operand<'tcx>>,
    shapes: &mut Shapes,
) {
    use rustc_middle::mir::AssertKind;
    match msg {
        AssertKind::BoundsCheck { len, index } => {
            tag(out, b'B');
            hash_operand(out, tcx, len, shapes);
            hash_operand(out, tcx, index, shapes);
        }
        AssertKind::Overflow(op, lhs, rhs) => {
            tag(out, b'O');
            u64_field(out, marker_of(op));
            hash_operand(out, tcx, lhs, shapes);
            hash_operand(out, tcx, rhs, shapes);
        }
        AssertKind::OverflowNeg(operand) => {
            tag(out, b'N');
            hash_operand(out, tcx, operand, shapes);
        }
        AssertKind::DivisionByZero(operand)
        | AssertKind::RemainderByZero(operand)
        | AssertKind::InvalidEnumConstruction(operand) => {
            tag(out, b'Z');
            hash_operand(out, tcx, operand, shapes);
        }
        AssertKind::MisalignedPointerDereference { required, found } => {
            tag(out, b'M');
            hash_operand(out, tcx, required, shapes);
            hash_operand(out, tcx, found, shapes);
        }
        AssertKind::NullPointerDereference | AssertKind::NullReferenceConstructed => tag(out, b'n'),
        other => {
            // Coroutine resume sites carry a kind the D-04 subset does not
            // cover; the marker keeps the stream deterministic.
            tag(out, b'?');
            u64_field(out, marker_of(other));
        }
    }
}

fn hash_rvalue<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    rvalue: &mir::Rvalue<'tcx>,
    shapes: &mut Shapes,
) {
    use rustc_middle::mir::Rvalue;
    match rvalue {
        Rvalue::Use(operand, retag) => {
            tag(out, b'v');
            u64_field(out, marker_of(&retag));
            hash_operand(out, tcx, operand, shapes);
        }
        Rvalue::Repeat(operand, count) => {
            tag(out, b'p');
            hash_operand(out, tcx, operand, shapes);
            hash_ty_const(out, tcx, *count, shapes);
        }
        Rvalue::Ref(region, borrow, place) => {
            tag(out, b'&');
            u64_field(out, marker_of(&region.kind()));
            u64_field(out, marker_of(borrow));
            hash_place(out, tcx, place, shapes);
        }
        Rvalue::ThreadLocalRef(def) => {
            // The static's identity rides its type shape, never its name
            // or def id (§2.4.2 "no name spelling", no item order).
            tag(out, b't');
            hash_ty(out, tcx, tcx.type_of(*def).skip_binder(), shapes);
        }
        Rvalue::RawPtr(kind, place) => {
            tag(out, b'*');
            u64_field(out, marker_of(kind));
            hash_place(out, tcx, place, shapes);
        }
        Rvalue::Cast(kind, operand, ty) => {
            tag(out, b'>');
            u64_field(out, marker_of(kind));
            hash_operand(out, tcx, operand, shapes);
            hash_ty(out, tcx, *ty, shapes);
        }
        Rvalue::BinaryOp(op, pair) => {
            tag(out, b'o');
            u64_field(out, marker_of(op));
            hash_operand(out, tcx, &pair.0, shapes);
            hash_operand(out, tcx, &pair.1, shapes);
        }
        Rvalue::UnaryOp(op, operand) => {
            tag(out, b'!');
            u64_field(out, marker_of(op));
            hash_operand(out, tcx, operand, shapes);
        }
        Rvalue::Discriminant(place) => {
            tag(out, b'J');
            hash_place(out, tcx, place, shapes);
        }
        Rvalue::Aggregate(kind, operands) => {
            tag(out, b'X');
            hash_aggregate_kind(out, tcx, kind, shapes);
            u32_field(out, u32::try_from(operands.len()).unwrap_or(u32::MAX));
            for operand in operands {
                hash_operand(out, tcx, operand, shapes);
            }
        }
        Rvalue::CopyForDeref(place) => {
            tag(out, b'y');
            hash_place(out, tcx, place, shapes);
        }
        Rvalue::WrapUnsafeBinder(operand, ty) => {
            tag(out, b'W');
            hash_operand(out, tcx, operand, shapes);
            hash_ty(out, tcx, *ty, shapes);
        }
        Rvalue::Reborrow(ty, mutability, place) => {
            tag(out, b'b');
            hash_ty(out, tcx, *ty, shapes);
            tag(
                out,
                u8::from(*mutability == rustc_middle::ty::Mutability::Mut),
            );
            hash_place(out, tcx, place, shapes);
        }
    }
}

fn hash_aggregate_kind<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    kind: &mir::AggregateKind<'tcx>,
    shapes: &mut Shapes,
) {
    match kind {
        mir::AggregateKind::Array(ty) => {
            tag(out, b'a');
            hash_ty(out, tcx, *ty, shapes);
        }
        mir::AggregateKind::Tuple => tag(out, b't'),
        mir::AggregateKind::Adt(def, variant, args, user_annotation, active_field) => {
            tag(out, b'A');
            // The Adt's structural shape: variant count and each variant's
            // field shapes — never the name or def id (INV-04). The
            // aggregate carries a DefId; the definition resolves through
            // the tcx.
            let adt = tcx.adt_def(*def);
            if shapes.enter(adt.did()) {
                u32_field(out, u32::try_from(adt.variants().len()).unwrap_or(u32::MAX));
                for variant in adt.variants() {
                    u32_field(out, u32::try_from(variant.fields.len()).unwrap_or(u32::MAX));
                    for field in &variant.fields {
                        hash_ty(out, tcx, field.ty(tcx, *args).skip_normalization(), shapes);
                    }
                }
                shapes.leave();
            } else {
                tag(out, b'~');
            }
            u32_field(out, variant.as_u32());
            hash_generic_args(out, tcx, *args, shapes);
            // The user annotation index is HIR bookkeeping; the active
            // field is structure.
            let _ = user_annotation;
            match active_field {
                Some(field) => u32_field(out, field.as_u32()),
                None => u32_field(out, u32::MAX),
            }
        }
        mir::AggregateKind::Closure(def, args) => {
            tag(out, b'F');
            hash_def_shape(out, *def, shapes);
            hash_generic_args(out, tcx, *args, shapes);
        }
        mir::AggregateKind::Coroutine(def, args) => {
            tag(out, b'G');
            hash_def_shape(out, *def, shapes);
            hash_generic_args(out, tcx, *args, shapes);
        }
        mir::AggregateKind::CoroutineClosure(def, args) => {
            tag(out, b'H');
            hash_def_shape(out, *def, shapes);
            hash_generic_args(out, tcx, *args, shapes);
        }
        mir::AggregateKind::RawPtr(ty, mutability) => {
            tag(out, b'*');
            hash_ty(out, tcx, *ty, shapes);
            tag(
                out,
                u8::from(*mutability == rustc_middle::ty::Mutability::Mut),
            );
        }
    }
}

pub(crate) fn hash_operand<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    operand: &mir::Operand<'tcx>,
    shapes: &mut Shapes,
) {
    match operand {
        mir::Operand::Copy(place) => {
            tag(out, b'c');
            hash_place(out, tcx, place, shapes);
        }
        mir::Operand::Move(place) => {
            tag(out, b'v');
            hash_place(out, tcx, place, shapes);
        }
        mir::Operand::Constant(constant) => {
            tag(out, b'k');
            // The `ConstOperand`'s span and user annotation are excluded;
            // the const's own type and value are the structure.
            hash_const_of(out, tcx, &constant.const_, shapes);
        }
        mir::Operand::RuntimeChecks(checks) => {
            tag(out, b'R');
            u64_field(out, marker_of(checks));
        }
    }
}

/// Hash the constant **by value** (§2.4.2 "consts-by-value"): a scalar
/// contributes its type shape and its bits; a `ty::Const` contributes its
/// type shape and its valtree value — the callee interface for a `FnDef` —
/// never the const's name (INV-04: no name spelling). An allocation
/// dereferences to its bytes; a provenance pointer hashes its size, never
/// the session-allocated id.
fn hash_const_of<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    constant: &mir::Const<'tcx>,
    shapes: &mut Shapes,
) {
    match constant {
        mir::Const::Val(value, ty) => {
            hash_ty(out, tcx, *ty, shapes);
            match value {
                mir::ConstValue::Scalar(scalar) => match scalar {
                    mir::interpret::Scalar::Int(scalar_int) => {
                        tag(out, b's');
                        u64_field(out, scalar_int.size().bytes());
                        out.extend_from_slice(&scalar_int.to_bits_unchecked().to_le_bytes());
                    }
                    mir::interpret::Scalar::Ptr(_, size) => {
                        // The provenance is a session-allocated id; its
                        // size is the structure that survives a rebuild.
                        tag(out, b'P');
                        u64_field(out, u64::from(size.get()));
                    }
                },
                mir::ConstValue::ZeroSized => tag(out, b'z'),
                mir::ConstValue::Slice { alloc_id, meta } => {
                    tag(out, b'l');
                    hash_allocation(out, tcx, *alloc_id, shapes);
                    u64_field(out, *meta);
                }
                mir::ConstValue::Indirect { alloc_id, offset } => {
                    tag(out, b'I');
                    hash_allocation(out, tcx, *alloc_id, shapes);
                    u64_field(out, offset.bytes());
                }
            }
        }
        mir::Const::Ty(ty, ty_const) => {
            tag(out, b'u');
            hash_ty(out, tcx, *ty, shapes);
            hash_ty_const(out, tcx, *ty_const, shapes);
        }
        mir::Const::Unevaluated(unevaluated, ty) => {
            tag(out, b'e');
            hash_ty(out, tcx, *ty, shapes);
            // The const item's identity rides its type and generic-args
            // shapes, never its name or def id (§2.4.2, INV-04).
            hash_generic_args(out, tcx, unevaluated.args, shapes);
        }
    }
}

/// The bytes of a constant allocation, through the store — never the
/// session-allocated id (INV-03: two derivations of the same const must
/// hash identically).
fn hash_allocation(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'_>,
    alloc_id: mir::interpret::AllocId,
    _shapes: &mut Shapes,
) {
    if let mir::interpret::GlobalAlloc::Memory(allocation) = tcx.global_alloc(alloc_id) {
        let allocation = allocation.inner();
        let range = rustc_middle::mir::interpret::alloc_range(
            rustc_abi::Size::ZERO,
            rustc_abi::Size::from_bytes(allocation.len()),
        );
        match allocation.get_bytes_strip_provenance(&tcx, range) {
            Ok(bytes) => {
                tag(out, b'M');
                u64_field(out, u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                out.extend_from_slice(bytes);
            }
            Err(_) => tag(out, b'0'),
        }
    } else {
        // A function or vtable allocation: the marker keeps the stream
        // deterministic (its identity rides the type shapes that name it
        // in the MIR).
        tag(out, b'0');
    }
}

/// Hash a `ty::Const` by its value: the kind discriminates — a `Value`
/// carries its type and valtree (the value); anything else hashes the
/// kind's opaque marker, deterministically for the pinned toolchain.
fn hash_ty_const<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    constant: rustc_middle::ty::Const<'tcx>,
    shapes: &mut Shapes,
) {
    match constant.kind() {
        rustc_middle::ty::ConstKind::Value(value) => {
            tag(out, b'V');
            hash_value(out, tcx, value, shapes);
        }
        other => {
            tag(out, b'?');
            u64_field(out, marker_of(&other));
        }
    }
}

/// The value a `ty::Const` carries: its type shape and the valtree —
/// leaves are scalars, branches are the fields in order (INV-04: two equal
/// consts of the same type hash identically, whatever their spelling).
fn hash_value<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    value: rustc_middle::ty::Value<'tcx>,
    shapes: &mut Shapes,
) {
    hash_ty(out, tcx, value.ty, shapes);
    if let Some(leaf) = value.try_to_leaf() {
        tag(out, b'L');
        u64_field(out, leaf.size().bytes());
        out.extend_from_slice(&leaf.to_bits_unchecked().to_le_bytes());
    } else if let Some(branch) = value.try_to_branch() {
        tag(out, b'B');
        usize_field(out, branch.len());
        for field in branch {
            hash_ty_const(out, tcx, *field, shapes);
        }
    } else {
        // Uninit or partial values: the marker keeps the stream
        // deterministic and the identity honest about the edge.
        tag(out, b'0');
    }
}

fn hash_place<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    place: &mir::Place<'tcx>,
    shapes: &mut Shapes,
) {
    tag(out, b'P');
    usize_field(out, place.local.as_usize());
    u32_field(
        out,
        u32::try_from(place.projection.len()).unwrap_or(u32::MAX),
    );
    for projection in place.projection {
        match projection {
            mir::ProjectionElem::Deref => tag(out, b'*'),
            mir::ProjectionElem::PhantomDeref => tag(out, b'/'),
            mir::ProjectionElem::Field(index, ty) => {
                tag(out, b'F');
                usize_field(out, index.as_usize());
                hash_ty(out, tcx, ty, shapes);
            }
            mir::ProjectionElem::Index(local) => {
                tag(out, b'I');
                usize_field(out, local.as_usize());
            }
            mir::ProjectionElem::ConstantIndex {
                offset,
                min_length,
                from_end,
            } => {
                tag(out, b'C');
                u64_field(out, offset);
                u64_field(out, min_length);
                tag(out, u8::from(from_end));
            }
            mir::ProjectionElem::Subslice { from, to, from_end } => {
                tag(out, b'S');
                u64_field(out, from);
                u64_field(out, to);
                tag(out, u8::from(from_end));
            }
            mir::ProjectionElem::Downcast(symbol, variant) => {
                // The variant *symbol* is a name (INV-04); the index is
                // the structure.
                tag(out, b'V');
                let _ = symbol;
                u32_field(out, variant.as_u32());
            }
            mir::ProjectionElem::OpaqueCast(ty) => {
                tag(out, b'O');
                hash_ty(out, tcx, ty, shapes);
            }
            mir::ProjectionElem::UnwrapUnsafeBinder(ty) => {
                tag(out, b'W');
                hash_ty(out, tcx, ty, shapes);
            }
            other @ mir::ProjectionElem::Wrap(_) => {
                tag(out, b'?');
                u64_field(out, marker_of(&other));
            }
        }
    }
}

/// Hash a type by **structural shape** (§2.4.2 "callee interfaces
/// (layout+shape)"): primitives by kind, products by their fields' shapes,
/// a `FnDef` by its signature's shapes — never by name, path, symbol, or
/// def id, so a rename or a reorder compiles nothing (INV-04).
/// Self-referential and over-deep types fold to a fixed marker, keeping
/// the walk deterministic and bounded.
/// Primitive scalars hash by their kind code: the shape, not a width
/// table the caller would have to maintain (§2.4.2).
fn hash_int_shape(out: &mut Vec<u8>, int: rustc_middle::ty::IntTy) {
    tag(out, b'i');
    tag(
        out,
        match int {
            rustc_middle::ty::IntTy::Isize => 0,
            rustc_middle::ty::IntTy::I8 => 1,
            rustc_middle::ty::IntTy::I16 => 2,
            rustc_middle::ty::IntTy::I32 => 3,
            rustc_middle::ty::IntTy::I64 => 4,
            rustc_middle::ty::IntTy::I128 => 5,
        },
    );
}

fn hash_uint_shape(out: &mut Vec<u8>, int: rustc_middle::ty::UintTy) {
    tag(out, b'u');
    tag(
        out,
        match int {
            rustc_middle::ty::UintTy::Usize => 0,
            rustc_middle::ty::UintTy::U8 => 1,
            rustc_middle::ty::UintTy::U16 => 2,
            rustc_middle::ty::UintTy::U32 => 3,
            rustc_middle::ty::UintTy::U64 => 4,
            rustc_middle::ty::UintTy::U128 => 5,
        },
    );
}

fn hash_float_shape(out: &mut Vec<u8>, float: rustc_middle::ty::FloatTy) {
    tag(out, b'f');
    tag(
        out,
        match float {
            rustc_middle::ty::FloatTy::F16 => 0,
            rustc_middle::ty::FloatTy::F32 => 1,
            rustc_middle::ty::FloatTy::F64 => 2,
            rustc_middle::ty::FloatTy::F128 => 3,
        },
    );
}

pub(crate) fn hash_ty<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    ty: Ty<'tcx>,
    shapes: &mut Shapes,
) {
    use rustc_middle::ty::TyKind;
    if !shapes.allow_type() {
        tag(out, b'~');
        return;
    }
    // The pinned nightly's `Ty::kind()` hands out `&TyKind`; the shape
    // helpers take the primitive kinds by value, so the bindings deref.
    match ty.kind() {
        TyKind::Bool => tag(out, b'b'),
        TyKind::Char => tag(out, b'c'),
        TyKind::Int(int) => hash_int_shape(out, *int),
        TyKind::Uint(int) => hash_uint_shape(out, *int),
        TyKind::Float(float) => hash_float_shape(out, *float),
        TyKind::Str => tag(out, b'S'),
        TyKind::Tuple(fields) => {
            tag(out, b'T');
            u32_field(out, u32::try_from(fields.len()).unwrap_or(u32::MAX));
            for field in *fields {
                hash_ty(out, tcx, field, shapes);
            }
        }
        TyKind::Adt(def, args) => {
            tag(out, b'A');
            hash_adt_shape(out, tcx, *def, *args, shapes);
        }
        TyKind::Ref(region, pointee, mutability) => {
            tag(out, b'&');
            u64_field(out, marker_of(&region.kind()));
            tag(
                out,
                u8::from(*mutability == rustc_middle::ty::Mutability::Mut),
            );
            hash_ty(out, tcx, *pointee, shapes);
        }
        TyKind::RawPtr(pointee, mutability) => {
            tag(out, b'*');
            tag(
                out,
                u8::from(*mutability == rustc_middle::ty::Mutability::Mut),
            );
            hash_ty(out, tcx, *pointee, shapes);
        }
        TyKind::Slice(pointee) => {
            tag(out, b'S');
            hash_ty(out, tcx, *pointee, shapes);
        }
        TyKind::Array(pointee, len) => {
            tag(out, b'a');
            hash_ty(out, tcx, *pointee, shapes);
            hash_ty_const(out, tcx, *len, shapes);
        }
        TyKind::FnDef(def, bound_args) => {
            // The callee interface: the signature's shapes, not the
            // callee's name (§2.4.2; INV-04 rename invariance).
            tag(out, b'F');
            hash_fndef_shape(out, tcx, *def, *bound_args, shapes);
        }
        TyKind::FnPtr(sig_tys, header) => {
            tag(out, b'P');
            // The pointer's signature: its tys and header carry the shape
            // (§2.4.2 "callee interfaces (layout+shape)").
            let sig_tys = sig_tys.skip_binder();
            tag(out, u8::from(!header.safety().is_safe()));
            u64_field(out, marker_of(&header.abi()));
            u32_field(
                out,
                u32::try_from(sig_tys.inputs().len()).unwrap_or(u32::MAX),
            );
            for input in sig_tys.inputs() {
                hash_ty(out, tcx, *input, shapes);
            }
            hash_ty(out, tcx, sig_tys.output(), shapes);
        }
        TyKind::Never => tag(out, b'!'),
        TyKind::Param(param) => {
            // Generic bodies hash their parameters by index: names are
            // spelling, indices are structure (§2.4.2).
            tag(out, b'p');
            u32_field(out, param.index);
        }
        other => {
            tag(out, b'?');
            u64_field(out, marker_of(&other));
        }
    }
}

/// The Adt's structural shape: variant count and each variant's field
/// shapes — never the name or def id (INV-04). Self-referential shapes
/// fold to the recursion marker.
fn hash_adt_shape<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    def: rustc_middle::ty::AdtDef<'tcx>,
    args: rustc_middle::ty::GenericArgs<'tcx>,
    shapes: &mut Shapes,
) {
    if shapes.enter(def.did()) {
        u32_field(out, u32::try_from(def.variants().len()).unwrap_or(u32::MAX));
        for variant in def.variants() {
            u32_field(out, u32::try_from(variant.fields.len()).unwrap_or(u32::MAX));
            for field in &variant.fields {
                hash_ty(out, tcx, field.ty(tcx, args).skip_normalization(), shapes);
            }
        }
        shapes.leave();
    } else {
        tag(out, b'~');
    }
    hash_generic_args(out, tcx, args, shapes);
}

/// The callee interface: the signature's shapes plus the generic args.
/// The binders are skipped: the early-bound params become indices the
/// walk already hashes structurally.
fn hash_fndef_shape<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    def: rustc_span::def_id::DefId,
    bound_args: rustc_middle::ty::Binder<'tcx, rustc_middle::ty::GenericArgs<'tcx>>,
    shapes: &mut Shapes,
) {
    if shapes.enter(def) {
        let signature = tcx.fn_sig(def).skip_binder().skip_binder();
        hash_fn_signature(out, tcx, signature, shapes);
        let args = bound_args.skip_binder();
        hash_generic_args(out, tcx, args, shapes);
        shapes.leave();
    } else {
        tag(out, b'~');
    }
}

pub(crate) fn hash_fn_signature<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    signature: rustc_middle::ty::FnSig<'tcx>,
    shapes: &mut Shapes,
) {
    tag(out, b's');
    tag(out, u8::from(!signature.safety().is_safe()));
    u32_field(
        out,
        u32::try_from(signature.inputs().len()).unwrap_or(u32::MAX),
    );
    for input in signature.inputs() {
        hash_ty(out, tcx, *input, shapes);
    }
    hash_ty(out, tcx, signature.output(), shapes);
}

pub(crate) fn hash_generic_args<'tcx>(
    out: &mut Vec<u8>,
    tcx: TyCtxt<'tcx>,
    args: rustc_middle::ty::GenericArgs<'tcx>,
    shapes: &mut Shapes,
) {
    tag(out, b'G');
    u32_field(out, u32::try_from(args.len()).unwrap_or(u32::MAX));
    for arg in args {
        match arg.kind() {
            rustc_middle::ty::GenericArgKind::Type(ty) => {
                tag(out, b't');
                hash_ty(out, tcx, ty, shapes);
            }
            rustc_middle::ty::GenericArgKind::Lifetime(region) => {
                tag(out, b'l');
                u64_field(out, marker_of(&region.kind()));
            }
            rustc_middle::ty::GenericArgKind::Const(constant) => {
                tag(out, b'c');
                hash_ty_const(out, tcx, constant, shapes);
            }
        }
    }
}

/// Hash a definition's structural role: whether it re-enters (the guard's
/// answer rides the stream), so recursive shapes stay deterministic. No
/// def id is written: a def index is HIR order, and an inserted item must
/// not look like a rebuild (§2.4.2 "no item order", INV-04).
fn hash_def_shape(out: &mut Vec<u8>, def: rustc_span::def_id::DefId, shapes: &mut Shapes) -> bool {
    if shapes.enter(def) {
        tag(out, b'D');
        shapes.leave();
        true
    } else {
        tag(out, b'~');
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{Shapes, TYPE_NODE_BUDGET};

    #[test]
    fn the_type_shape_walk_has_a_finite_node_budget() {
        let mut shapes = Shapes::new();
        for _ in 0..TYPE_NODE_BUDGET {
            assert!(shapes.allow_type());
        }
        assert!(!shapes.allow_type(), "the walk stops at the budget");
    }
}
